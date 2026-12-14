use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use vortex_mac::{
    ConflictEntry, DeployMethod, DiscoveredGame, FomodConfig, InstallOptions, NEXUS_API_BASE,
    State, auth_clear, auth_set, deploy, detect_conflicts, drain_nxm_queue, game_add, game_remove,
    inspect_fomod, load_api_key, load_state, mod_install, mod_order, mod_remove, mod_set_enabled,
    nxm_handle_with_base, parse_nxm_url, purge, resolve_root, scan_games,
};

fn main() -> eframe::Result {
    let mut root_arg: Option<PathBuf> = None;
    let mut startup_nxm: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => {
                if let Some(dir) = args.next() {
                    root_arg = Some(PathBuf::from(dir));
                }
            }
            "--nxm" => {
                if let Some(url) = args.next() {
                    startup_nxm.push(url);
                }
            }
            other if other.starts_with("nxm://") => startup_nxm.push(other.to_string()),
            _ => {}
        }
    }

    let root = match resolve_root(root_arg) {
        Ok(dir) => dir,
        Err(msg) => {
            eprintln!("error: {msg}");
            std::process::exit(1);
        }
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VortexMac")
            .with_inner_size([960.0, 620.0])
            .with_min_inner_size([720.0, 460.0]),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        "VortexMac",
        native_options,
        Box::new(move |_cc| {
            let mut app = VortexApp::new(root);
            for url in startup_nxm {
                app.start_nxm_download(url);
            }
            Ok(Box::new(app))
        }),
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ModConflictInfo {
    wins: usize,
    losers_to: BTreeSet<String>,
    paths: Vec<String>,
}

fn summarize_conflicts(entries: &[ConflictEntry]) -> BTreeMap<String, ModConflictInfo> {
    let mut map: BTreeMap<String, ModConflictInfo> = BTreeMap::new();
    for entry in entries {
        for m in &entry.mods {
            let info = map.entry(m.clone()).or_default();
            info.paths
                .push(format!("{} (winner: {})", entry.path, entry.winner));
            if m == &entry.winner {
                info.wins += 1;
            } else {
                info.losers_to.insert(entry.winner.clone());
            }
        }
    }
    map
}

#[derive(Clone, Debug)]
enum DownloadStatus {
    Downloading,
    Done(String),
    Failed(String),
}

#[derive(Clone, Debug)]
struct DownloadJob {
    label: String,
    status: DownloadStatus,
    needs_refresh: bool,
}

struct PendingFomod {
    game: String,
    source: PathBuf,
    strip_root: bool,
    config: FomodConfig,
    selected: BTreeSet<(usize, usize, usize)>,
}

struct VortexApp {
    root: PathBuf,
    state: State,
    selected_game: Option<String>,
    conflicts: Vec<ConflictEntry>,
    conflict_map: BTreeMap<String, ModConflictInfo>,
    discovered: Vec<DiscoveredGame>,
    default_method: DeployMethod,
    strip_root: bool,
    status: Option<(bool, String)>,

    show_add_game: bool,
    new_game_name: String,
    new_game_target: String,
    new_game_domain: String,

    show_settings: bool,
    api_key_configured: bool,
    api_key_input: String,

    pending_fomod: Option<PendingFomod>,
    nxm_input: String,
    downloads: Arc<Mutex<Vec<DownloadJob>>>,
    last_queue_poll: Option<Instant>,
}

impl VortexApp {
    fn new(root: PathBuf) -> Self {
        let mut app = Self {
            root,
            state: State::default(),
            selected_game: None,
            conflicts: Vec::new(),
            conflict_map: BTreeMap::new(),
            discovered: Vec::new(),
            default_method: DeployMethod::Clone,
            strip_root: false,
            status: None,
            show_add_game: false,
            new_game_name: String::new(),
            new_game_target: String::new(),
            new_game_domain: String::new(),
            show_settings: false,
            api_key_configured: false,
            api_key_input: String::new(),
            pending_fomod: None,
            nxm_input: String::new(),
            downloads: Arc::new(Mutex::new(Vec::new())),
            last_queue_poll: Instant::now().checked_sub(Duration::from_secs(10)),
        };
        app.refresh();
        app.poll_nxm_queue();
        app
    }

    fn set_ok(&mut self, msg: impl Into<String>) {
        self.status = Some((false, msg.into().trim().to_string()));
    }

    fn set_err(&mut self, msg: impl Into<String>) {
        self.status = Some((true, msg.into().trim().to_string()));
    }

    fn refresh(&mut self) {
        self.api_key_configured = load_api_key(&self.root).ok().flatten().is_some();
        match load_state(&self.root) {
            Ok(st) => {
                self.state = st;
                if let Some(ref sel) = self.selected_game
                    && !self.state.games.contains_key(sel)
                {
                    self.selected_game = None;
                }
                if self.selected_game.is_none() {
                    self.selected_game = self.state.games.keys().next().cloned();
                }
                self.refresh_conflicts();
            }
            Err(e) => self.set_err(e),
        }
    }

    fn refresh_conflicts(&mut self) {
        self.conflicts.clear();
        self.conflict_map.clear();
        let Some(ref game) = self.selected_game else {
            return;
        };
        match detect_conflicts(&self.root, game) {
            Ok(list) => {
                self.conflict_map = summarize_conflicts(&list);
                self.conflicts = list;
            }
            Err(e) => self.set_err(e),
        }
    }

    fn run_action(&mut self, f: impl FnOnce(&Path, &mut Vec<u8>) -> Result<(), String>) {
        let mut buf = Vec::new();
        match f(&self.root, &mut buf) {
            Ok(()) => {
                let text = String::from_utf8_lossy(&buf).into_owned();
                self.refresh();
                self.set_ok(text);
            }
            Err(e) => self.set_err(e),
        }
    }

    fn install_source(&mut self, source: PathBuf) {
        let Some(game) = self.selected_game.clone() else {
            self.set_err("Select or register a game before installing a mod");
            return;
        };
        let strip_root = self.strip_root;
        match inspect_fomod(&source, strip_root) {
            Ok(Some(config)) => {
                let mut selected = BTreeSet::new();
                for (si, step) in config.steps.iter().enumerate() {
                    for (gi, group) in step.groups.iter().enumerate() {
                        match group.kind.as_str() {
                            "SelectAll" => {
                                for pi in 0..group.plugins.len() {
                                    selected.insert((si, gi, pi));
                                }
                            }
                            "SelectExactlyOne" | "SelectAtLeastOne" => {
                                if let Some(pi) = group
                                    .plugins
                                    .iter()
                                    .position(|p| p.recommended)
                                    .or_else(|| (!group.plugins.is_empty()).then_some(0))
                                {
                                    selected.insert((si, gi, pi));
                                }
                            }
                            _ => {
                                for (pi, p) in group.plugins.iter().enumerate() {
                                    if p.recommended {
                                        selected.insert((si, gi, pi));
                                    }
                                }
                            }
                        }
                    }
                }
                self.pending_fomod = Some(PendingFomod {
                    game,
                    source,
                    strip_root,
                    config,
                    selected,
                });
            }
            Ok(None) => {
                self.run_action(|root, out| {
                    mod_install(
                        root,
                        &game,
                        &source,
                        InstallOptions {
                            name_override: None,
                            strip_root,
                            fomod_defaults: false,
                            fomod_select: &[],
                            fomod_selected_indices: None,
                        },
                        out,
                    )
                });
            }
            Err(e) => self.set_err(e),
        }
    }

    fn start_nxm_download(&mut self, raw_url: String) {
        let trimmed = raw_url.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let label = match parse_nxm_url(&trimmed) {
            Ok(link) => format!("{} #{} (file {})", link.domain, link.mod_id, link.file_id),
            Err(e) => {
                self.set_err(e);
                return;
            }
        };

        let idx = {
            let Ok(mut list) = self.downloads.lock() else {
                return;
            };
            list.push(DownloadJob {
                label,
                status: DownloadStatus::Downloading,
                needs_refresh: false,
            });
            list.len() - 1
        };

        let root = self.root.clone();
        let strip_root = self.strip_root;
        let downloads = Arc::clone(&self.downloads);
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let res =
                nxm_handle_with_base(&root, &trimmed, false, strip_root, NEXUS_API_BASE, &mut buf);
            if let Ok(mut list) = downloads.lock()
                && let Some(job) = list.get_mut(idx)
            {
                match res {
                    Ok(()) => {
                        job.status =
                            DownloadStatus::Done(String::from_utf8_lossy(&buf).trim().to_string());
                        job.needs_refresh = true;
                    }
                    Err(e) => {
                        job.status = DownloadStatus::Failed(e);
                        job.needs_refresh = true;
                    }
                }
            }
        });
    }

    fn poll_nxm_queue(&mut self) {
        if let Ok(urls) = drain_nxm_queue(&self.root) {
            for url in urls {
                self.start_nxm_download(url);
            }
        }
        let mut finished_msg: Option<(bool, String)> = None;
        if let Ok(mut list) = self.downloads.lock() {
            for job in list.iter_mut() {
                if job.needs_refresh {
                    job.needs_refresh = false;
                    match &job.status {
                        DownloadStatus::Done(msg) => finished_msg = Some((false, msg.clone())),
                        DownloadStatus::Failed(err) => finished_msg = Some((true, err.clone())),
                        DownloadStatus::Downloading => {}
                    }
                }
            }
        }
        if let Some((is_err, msg)) = finished_msg {
            self.refresh();
            self.status = Some((is_err, msg));
        }
    }

    fn draw_top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("VortexMac");
                ui.separator();
                ui.label("nxm://");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.nxm_input)
                        .hint_text("Paste nxm://... link")
                        .desired_width(280.0),
                );
                let submit = ui.button("Download").clicked()
                    || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                if submit && !self.nxm_input.trim().is_empty() {
                    let url = std::mem::take(&mut self.nxm_input);
                    self.start_nxm_download(url);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Settings").clicked() {
                        self.show_settings = true;
                    }
                    let key_label = if self.api_key_configured {
                        "API Key: Set"
                    } else {
                        "API Key: Not Set"
                    };
                    ui.weak(key_label);
                });
            });
        });
    }

    fn draw_sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("sidebar")
            .default_size(240.0)
            .resizable(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Games");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("+ Add").clicked() {
                            self.show_add_game = true;
                        }
                        if ui.button("Scan").clicked() {
                            match scan_games(None, None) {
                                Ok(found) => {
                                    let count = found.len();
                                    self.discovered = found;
                                    self.set_ok(format!(
                                        "Found {count} native macOS Steam game(s)"
                                    ));
                                }
                                Err(e) => self.set_err(e),
                            }
                        }
                    });
                });
                ui.separator();

                let game_keys: Vec<(String, usize, usize, Option<String>, bool)> = self
                    .state
                    .games
                    .iter()
                    .map(|(k, g)| {
                        let enabled = g.mods.iter().filter(|m| m.enabled).count();
                        (
                            k.clone(),
                            g.mods.len(),
                            enabled,
                            g.domain.clone(),
                            !g.deployed.is_empty(),
                        )
                    })
                    .collect();

                let mut to_select = None;
                let mut to_remove = None;

                egui::ScrollArea::vertical().show(ui, |ui| {
                    if game_keys.is_empty() {
                        ui.weak("No games registered yet.");
                        ui.weak("Click Scan for Steam games or + Add.");
                    }
                    for (name, total, enabled, domain, has_deployed) in game_keys {
                        let is_selected = self.selected_game.as_deref() == Some(name.as_str());
                        ui.horizontal(|ui| {
                            let label = match domain {
                                Some(ref d) => format!("{name} ({enabled}/{total}) [{d}]"),
                                None => format!("{name} ({enabled}/{total})"),
                            };
                            if ui.selectable_label(is_selected, label).clicked() {
                                to_select = Some(name.clone());
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(!has_deployed, egui::Button::new("×").small())
                                        .on_disabled_hover_text("Purge deployed files first")
                                        .clicked()
                                    {
                                        to_remove = Some(name.clone());
                                    }
                                },
                            );
                        });
                    }

                    if !self.discovered.is_empty() {
                        ui.add_space(12.0);
                        ui.separator();
                        ui.strong("Discovered (Steam)");
                        let discovered = self.discovered.clone();
                        for dg in discovered {
                            let already = self.state.games.contains_key(&dg.id)
                                || self
                                    .state
                                    .games
                                    .values()
                                    .any(|g| g.domain.as_deref() == Some(dg.domain.as_str()));
                            ui.horizontal(|ui| {
                                ui.label(&dg.id)
                                    .on_hover_text(dg.target.display().to_string());
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if already {
                                            ui.weak("Added");
                                        } else if ui.small_button("+ Register").clicked() {
                                            let mut created_stop = None;
                                            let dir_ok = if dg.target.exists() {
                                                true
                                            } else {
                                                let mut existing_ancestor = dg.target.as_path();
                                                while let Some(parent) = existing_ancestor.parent()
                                                {
                                                    existing_ancestor = parent;
                                                    if existing_ancestor.exists() {
                                                        break;
                                                    }
                                                }
                                                created_stop =
                                                    Some(existing_ancestor.to_path_buf());
                                                match fs::create_dir_all(&dg.target) {
                                                    Ok(()) => true,
                                                    Err(e) => {
                                                        self.set_err(format!(
                                                            "failed to create {}: {e}",
                                                            dg.target.display()
                                                        ));
                                                        false
                                                    }
                                                }
                                            };
                                            if dir_ok {
                                                let target_str =
                                                    dg.target.to_string_lossy().into_owned();
                                                let mut buf = Vec::new();
                                                match game_add(
                                                    &self.root,
                                                    &dg.id,
                                                    &target_str,
                                                    Some(&dg.domain),
                                                    &mut buf,
                                                ) {
                                                    Ok(()) => {
                                                        self.refresh();
                                                        self.selected_game = Some(dg.id.clone());
                                                        self.refresh_conflicts();
                                                        self.set_ok(
                                                            String::from_utf8_lossy(&buf)
                                                                .into_owned(),
                                                        );
                                                    }
                                                    Err(e) => {
                                                        if let Some(stop) = created_stop {
                                                            let mut cur = Some(dg.target.as_path());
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
                                                        self.set_err(e);
                                                    }
                                                }
                                            }
                                        }
                                    },
                                );
                            });
                        }
                    }
                });

                if let Some(name) = to_select {
                    self.selected_game = Some(name);
                    self.refresh_conflicts();
                }
                if let Some(name) = to_remove {
                    self.run_action(|root, out| game_remove(root, &name, out));
                }
            });
    }

    fn draw_bottom_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("bottom_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let has_game = self.selected_game.is_some();
                if ui
                    .add_enabled(has_game, egui::Button::new("Install Archive…"))
                    .clicked()
                    && let Some(path) = pick_mac_file("Select a .zip, .7z, or .rar mod archive")
                {
                    self.install_source(path);
                }
                ui.checkbox(&mut self.strip_root, "Strip root")
                    .on_hover_text("Unwrap a single top-level folder inside installed archives");
                ui.weak("or drop .zip / .7z / .rar onto window");

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let game = self.selected_game.clone();
                    if ui
                        .add_enabled(game.is_some(), egui::Button::new("Purge"))
                        .clicked()
                        && let Some(ref g) = game
                    {
                        self.run_action(|root, out| purge(root, g, out));
                    }
                    let method = self.default_method;
                    if ui
                        .add_enabled(game.is_some(), egui::Button::new("Deploy"))
                        .clicked()
                        && let Some(ref g) = game
                    {
                        self.run_action(|root, out| deploy(root, g, method, out));
                    }
                    egui::ComboBox::from_id_salt("deploy_method")
                        .selected_text(match self.default_method {
                            DeployMethod::Clone => "Clone (APFS)",
                            DeployMethod::Symlink => "Symlink",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.default_method,
                                DeployMethod::Clone,
                                "Clone (APFS)",
                            );
                            ui.selectable_value(
                                &mut self.default_method,
                                DeployMethod::Symlink,
                                "Symlink",
                            );
                        });
                });
            });

            // Download queue + status line
            let active_jobs: Vec<DownloadJob> = self
                .downloads
                .lock()
                .map(|l| l.iter().rev().take(3).cloned().collect())
                .unwrap_or_default();
            if !active_jobs.is_empty() || self.status.is_some() {
                ui.separator();
            }
            for job in active_jobs {
                ui.horizontal(|ui| match job.status {
                    DownloadStatus::Downloading => {
                        ui.spinner();
                        ui.label(format!("NXM downloading {}…", job.label));
                    }
                    DownloadStatus::Done(msg) => {
                        ui.colored_label(
                            egui::Color32::from_rgb(90, 200, 120),
                            format!("NXM {} — {msg}", job.label),
                        );
                    }
                    DownloadStatus::Failed(err) => {
                        ui.colored_label(
                            egui::Color32::from_rgb(240, 100, 90),
                            format!("NXM {} — {err}", job.label),
                        );
                    }
                });
            }
            if let Some((is_err, ref msg)) = self.status {
                let color = if is_err {
                    egui::Color32::from_rgb(240, 100, 90)
                } else {
                    egui::Color32::from_rgb(120, 210, 140)
                };
                ui.colored_label(color, msg);
            }
        });
    }

    fn draw_main_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            let Some(game_name) = self.selected_game.clone() else {
                ui.centered_and_justified(|ui| {
                    ui.label("Select a game from the left sidebar, or click Scan / + Add.");
                });
                return;
            };
            let Some(game) = self.state.games.get(&game_name).cloned() else {
                return;
            };

            ui.horizontal(|ui| {
                ui.heading(&game_name);
                if let Some(ref dom) = game.domain {
                    ui.weak(format!("nexusmods.com/{dom}"));
                }
            });
            ui.small(format!(
                "Target: {}   •   {} deployed   •   {} conflict(s)",
                game.target,
                game.deployed.len(),
                self.conflicts.len()
            ));
            ui.separator();

            if game.mods.is_empty() {
                ui.add_space(24.0);
                ui.label("No mods installed yet.");
                ui.weak("Drag and drop a .zip, .7z, or .rar archive onto this window, or click Install Archive below.");
                return;
            }

            let total = game.mods.len();
            let mut toggle_action: Option<(String, bool)> = None;
            let mut order_action: Option<(String, usize)> = None;
            let mut remove_action: Option<String> = None;

            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.weak("Priority order 1..N (higher priority number wins conflicts)");
                ui.add_space(4.0);
                for (idx, m) in game.mods.iter().enumerate() {
                    let priority = idx + 1;
                    let is_deployed = game.deployed.values().any(|owner| owner == &m.name);
                    ui.horizontal(|ui| {
                        ui.monospace(format!("{priority:>2}"));
                        let mut enabled = m.enabled;
                        if ui.checkbox(&mut enabled, "").changed() {
                            toggle_action = Some((m.name.clone(), enabled));
                        }
                        if m.enabled {
                            ui.strong(&m.name);
                        } else {
                            ui.weak(&m.name);
                        }

                        if let Some(info) = self.conflict_map.get(&m.name) {
                            let (color, badge) = if info.losers_to.is_empty() {
                                (
                                    egui::Color32::from_rgb(90, 200, 120),
                                    format!("Wins {}", info.wins),
                                )
                            } else {
                                let winners: Vec<&str> =
                                    info.losers_to.iter().map(String::as_str).collect();
                                (
                                    egui::Color32::from_rgb(240, 175, 70),
                                    format!("Winner: {}", winners.join(", ")),
                                )
                            };
                            ui.colored_label(color, format!("[{badge}]"))
                                .on_hover_text(info.paths.join("\n"));
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!is_deployed, egui::Button::new("Remove").small())
                                .on_disabled_hover_text("Purge or re-deploy before removing")
                                .clicked()
                            {
                                remove_action = Some(m.name.clone());
                            }
                            if ui
                                .add_enabled(priority > 1, egui::Button::new("▼").small())
                                .on_hover_text("Lower priority")
                                .clicked()
                            {
                                order_action = Some((m.name.clone(), priority - 1));
                            }
                            if ui
                                .add_enabled(priority < total, egui::Button::new("▲").small())
                                .on_hover_text("Raise priority (wins conflicts)")
                                .clicked()
                            {
                                order_action = Some((m.name.clone(), priority + 1));
                            }
                        });
                    });
                    ui.separator();
                }
            });

            if let Some((name, enabled)) = toggle_action {
                self.run_action(|root, out| mod_set_enabled(root, &game_name, &name, enabled, out));
            }
            if let Some((name, new_prio)) = order_action {
                self.run_action(|root, out| mod_order(root, &game_name, &name, new_prio, out));
            }
            if let Some(name) = remove_action {
                self.run_action(|root, out| mod_remove(root, &game_name, &name, out));
            }
        });
    }

    fn draw_modals(&mut self, ctx: &egui::Context) {
        if self.show_add_game {
            let mut open = true;
            let mut do_add = false;
            egui::Window::new("Add Game")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.text_edit_singleline(&mut self.new_game_name);
                    });
                    ui.horizontal(|ui| {
                        ui.label("Target dir:");
                        ui.text_edit_singleline(&mut self.new_game_target);
                        if ui.button("Browse…").clicked()
                            && let Some(dir) = pick_mac_folder("Select game mods folder")
                        {
                            self.new_game_target = dir.to_string_lossy().into_owned();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Nexus domain:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_game_domain)
                                .hint_text("optional, e.g. baldursgate3"),
                        );
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Add").clicked() {
                            do_add = true;
                        }
                        if ui.button("Cancel").clicked() {
                            self.show_add_game = false;
                        }
                    });
                });
            if !open {
                self.show_add_game = false;
            }
            if do_add {
                let name = self.new_game_name.trim().to_string();
                let target = self.new_game_target.trim().to_string();
                let domain = self.new_game_domain.trim().to_string();
                let dom_opt = (!domain.is_empty()).then_some(domain);
                let mut buf = Vec::new();
                match game_add(&self.root, &name, &target, dom_opt.as_deref(), &mut buf) {
                    Ok(()) => {
                        self.show_add_game = false;
                        self.new_game_name.clear();
                        self.new_game_target.clear();
                        self.new_game_domain.clear();
                        self.selected_game = Some(name);
                        self.refresh();
                        self.set_ok(String::from_utf8_lossy(&buf));
                    }
                    Err(e) => self.set_err(e),
                }
            }
        }

        if self.show_settings {
            let mut open = true;
            let mut save_key = false;
            let mut clear_key = false;
            egui::Window::new("Settings")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.strong("Nexus Mods API Key");
                    ui.label(if self.api_key_configured {
                        "Status: Configured (stored in auth.key with 0600 permissions)"
                    } else {
                        "Status: Not configured"
                    });
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.api_key_input)
                                .password(true)
                                .hint_text("Paste Nexus personal API key"),
                        );
                        if ui.button("Save").clicked() {
                            save_key = true;
                        }
                        if ui
                            .add_enabled(self.api_key_configured, egui::Button::new("Clear"))
                            .clicked()
                        {
                            clear_key = true;
                        }
                    });
                    ui.add_space(10.0);
                    ui.separator();
                    ui.strong("Default Deploy Method");
                    ui.radio_value(
                        &mut self.default_method,
                        DeployMethod::Clone,
                        "Clone (APFS copy-on-write)",
                    );
                    ui.radio_value(
                        &mut self.default_method,
                        DeployMethod::Symlink,
                        "Symlink (zero copy)",
                    );
                    ui.add_space(8.0);
                    ui.weak(format!("Root directory: {}", self.root.display()));
                });
            if !open {
                self.show_settings = false;
            }
            if save_key {
                let key = std::mem::take(&mut self.api_key_input);
                self.run_action(|root, out| auth_set(root, Some(&key), out));
            }
            if clear_key {
                self.run_action(auth_clear);
            }
        }

        if self.pending_fomod.is_some() {
            let mut install_selected: Option<bool> = None;
            let mut cancel = false;
            if let Some(ref mut fomod) = self.pending_fomod {
                egui::Window::new("FOMOD Installer Options")
                    .collapsible(false)
                    .default_width(420.0)
                    .show(ctx, |ui| {
                        ui.weak(format!("Archive: {}", fomod.source.display()));
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .max_height(320.0)
                            .show(ui, |ui| {
                                for (si, step) in fomod.config.steps.iter().enumerate() {
                                    ui.strong(&step.name);
                                    for (gi, group) in step.groups.iter().enumerate() {
                                        ui.label(format!("{} ({})", group.name, group.kind));
                                        let single = matches!(
                                            group.kind.as_str(),
                                            "SelectExactlyOne" | "SelectAtMostOne"
                                        );
                                        for (pi, plugin) in group.plugins.iter().enumerate() {
                                            let key = (si, gi, pi);
                                            let mut checked = fomod.selected.contains(&key);
                                            let label = if plugin.recommended {
                                                format!("{} (Recommended)", plugin.name)
                                            } else {
                                                plugin.name.clone()
                                            };
                                            let resp = if single {
                                                ui.radio(checked, label)
                                            } else {
                                                ui.checkbox(&mut checked, label)
                                            };
                                            if !plugin.description.is_empty() {
                                                resp.clone().on_hover_text(&plugin.description);
                                            }
                                            if resp.clicked() {
                                                if single {
                                                    let was_selected = checked;
                                                    for other_pi in 0..group.plugins.len() {
                                                        fomod.selected.remove(&(si, gi, other_pi));
                                                    }
                                                    if !(group.kind == "SelectAtMostOne"
                                                        && was_selected)
                                                    {
                                                        fomod.selected.insert(key);
                                                    }
                                                } else if checked {
                                                    fomod.selected.insert(key);
                                                } else {
                                                    fomod.selected.remove(&key);
                                                }
                                            }
                                        }
                                        ui.add_space(6.0);
                                    }
                                }
                            });
                        ui.separator();
                        ui.horizontal(|ui| {
                            if ui.button("Install Selected").clicked() {
                                install_selected = Some(false);
                            }
                            if ui.button("Install Defaults").clicked() {
                                install_selected = Some(true);
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                    });
            }
            if cancel {
                self.pending_fomod = None;
            } else if let Some(use_defaults) = install_selected
                && let Some(fomod) = self.pending_fomod.take()
            {
                let picks: Vec<(usize, usize, usize)> = if use_defaults {
                    Vec::new()
                } else {
                    fomod.selected.into_iter().collect()
                };
                self.run_action(|root, out| {
                    mod_install(
                        root,
                        &fomod.game,
                        &fomod.source,
                        InstallOptions {
                            name_override: None,
                            strip_root: fomod.strip_root,
                            fomod_defaults: use_defaults,
                            fomod_select: &[],
                            fomod_selected_indices: (!use_defaults).then_some(picks.as_slice()),
                        },
                        out,
                    )
                });
            }
        }
    }
}

impl eframe::App for VortexApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let should_poll = self
            .last_queue_poll
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500));
        if should_poll {
            self.last_queue_poll = Some(Instant::now());
            self.poll_nxm_queue();
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        // Handle drag-and-drop archives anywhere on the window.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        for path in dropped {
            self.install_source(path);
        }

        self.draw_top_bar(ui);
        self.draw_bottom_bar(ui);
        self.draw_sidebar(ui);
        self.draw_main_panel(ui);
        self.draw_modals(&ctx);

        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let rect = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("drop_overlay"),
            ));
            painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(160));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop mod archive (.zip / .7z / .rar) to install",
                egui::FontId::proportional(20.0),
                egui::Color32::WHITE,
            );
        }
    }
}

// Native macOS dialogs via built-in osascript (zero extra crate dependencies).
fn pick_mac_folder(prompt: &str) -> Option<PathBuf> {
    let escaped = prompt.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("POSIX path of (choose folder with prompt \"{escaped}\")");
    let out = Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn pick_mac_file(prompt: &str) -> Option<PathBuf> {
    let escaped = prompt.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("POSIX path of (choose file with prompt \"{escaped}\")");
    let out = Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

#[cfg(test)]
mod gui_tests {
    use super::*;

    #[test]
    fn conflict_summary_identifies_winners_and_losers() {
        let entries = vec![
            ConflictEntry {
                path: "textures/sky.dds".into(),
                winner: "override".into(),
                mods: vec!["base".into(), "override".into()],
            },
            ConflictEntry {
                path: "scripts/init.lua".into(),
                winner: "override".into(),
                mods: vec!["base".into(), "mid".into(), "override".into()],
            },
        ];
        let map = summarize_conflicts(&entries);
        assert_eq!(map["override"].wins, 2);
        assert!(map["override"].losers_to.is_empty());
        assert_eq!(map["base"].wins, 0);
        assert!(map["base"].losers_to.contains("override"));
        assert_eq!(map["mid"].paths.len(), 1);
    }

    #[test]
    fn gui_app_refreshes_and_installs_mod_headless() {
        let dir = std::env::temp_dir().join(format!("vortex-mac-gui-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("state");
        let game = dir.join("game");
        let mod_a = dir.join("mod_a");
        let mod_b = dir.join("mod_b");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&mod_a).unwrap();
        fs::create_dir_all(&mod_b).unwrap();
        fs::write(mod_a.join("shared.txt"), "A").unwrap();
        fs::write(mod_b.join("shared.txt"), "B").unwrap();

        game_add(
            &root,
            "stardew",
            game.to_str().unwrap(),
            Some("stardewvalley"),
            &mut Vec::new(),
        )
        .unwrap();

        let mut app = VortexApp::new(root.clone());
        assert_eq!(app.selected_game.as_deref(), Some("stardew"));
        app.install_source(mod_a);
        app.install_source(mod_b);
        assert_eq!(app.state.games["stardew"].mods.len(), 2);
        assert_eq!(app.conflicts.len(), 1);
        assert_eq!(app.conflict_map["mod_b"].wins, 1);
        assert!(app.conflict_map["mod_a"].losers_to.contains("mod_b"));

        let _ = fs::remove_dir_all(&dir);
    }
}
