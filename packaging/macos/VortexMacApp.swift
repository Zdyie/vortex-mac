import AppKit
import SwiftUI
import UniformTypeIdentifiers

// MARK: - Bridge DTOs (mirror src/bin/vortex-mac-bridge.rs)

struct UiPrefs: Codable, Equatable, Sendable {
    var defaultMethod: String
    var stripRoot: Bool
    var watchDownloads: Bool
    var inspectorOpen: Bool

    enum CodingKeys: String, CodingKey {
        case defaultMethod = "default_method"
        case stripRoot = "strip_root"
        case watchDownloads = "watch_downloads"
        case inspectorOpen = "inspector_open"
    }

    static let defaults = UiPrefs(
        defaultMethod: "clone",
        stripRoot: true,
        watchDownloads: false,
        inspectorOpen: true
    )
}

struct SnapshotDTO: Codable, Sendable {
    let root: String
    let apiKeyConfigured: Bool
    let uiPrefs: UiPrefs
    let games: [GameDTO]

    enum CodingKeys: String, CodingKey {
        case root
        case apiKeyConfigured = "api_key_configured"
        case uiPrefs = "ui_prefs"
        case games
    }
}

struct GameDTO: Codable, Identifiable, Equatable, Sendable {
    let id: String
    let target: String
    let domain: String?
    let isBg3: Bool
    let deployedCount: Int
    let pendingDeploy: Bool
    let mods: [ModDTO]
    let conflicts: [ConflictDTO]

    enum CodingKeys: String, CodingKey {
        case id, target, domain, mods, conflicts
        case isBg3 = "is_bg3"
        case deployedCount = "deployed_count"
        case pendingDeploy = "pending_deploy"
    }

    var enabledCount: Int { mods.filter(\.enabled).count }
}

struct ModDTO: Codable, Identifiable, Equatable, Sendable {
    let name: String
    let enabled: Bool
    let priority: Int
    let deployedFilesCount: Int
    let stagedFiles: [String]
    let totalBytes: UInt64

    var id: String { name }

    enum CodingKeys: String, CodingKey {
        case name, enabled, priority
        case deployedFilesCount = "deployed_files_count"
        case stagedFiles = "staged_files"
        case totalBytes = "total_bytes"
    }
}

struct ConflictDTO: Codable, Identifiable, Equatable, Sendable {
    let path: String
    let winner: String
    let mods: [String]

    var id: String { path }
}

struct DiscoveredGameDTO: Codable, Identifiable, Equatable, Sendable {
    let id: String
    let domain: String
    let target: String
    let targetExists: Bool
    let alreadyRegistered: Bool

    enum CodingKeys: String, CodingKey {
        case id, domain, target
        case targetExists = "target_exists"
        case alreadyRegistered = "already_registered"
    }
}

struct ActionMessageDTO: Codable, Sendable {
    let message: String
}

struct FomodInspectDTO: Codable, Sendable {
    let fomod: FomodConfigDTO?
}

struct FomodConfigDTO: Codable, Sendable {
    let required: [FomodMappingDTO]
    let steps: [FomodStepDTO]
}

struct FomodStepDTO: Codable, Sendable {
    let name: String
    let groups: [FomodGroupDTO]
}

struct FomodGroupDTO: Codable, Sendable {
    let name: String
    let kind: String
    let plugins: [FomodPluginDTO]
}

struct FomodPluginDTO: Codable, Sendable {
    let name: String
    let description: String
    let recommended: Bool
    let files: [FomodMappingDTO]
}

struct FomodMappingDTO: Codable, Sendable {
    let source: String
    let destination: String
    let isFolder: Bool

    enum CodingKeys: String, CodingKey {
        case source, destination
        case isFolder = "is_folder"
    }
}

struct PendingWatchEntryDTO: Codable, Equatable, Sendable {
    let path: String
    let size: UInt64
    let mtimeSecs: UInt64
    let mtimeNanos: UInt32

    enum CodingKeys: String, CodingKey {
        case path, size
        case mtimeSecs = "mtime_secs"
        case mtimeNanos = "mtime_nanos"
    }
}

struct WatchSnapshotDTO: Codable, Sendable {
    let dir: String
    let seen: [String]
}

struct WatchPollDTO: Codable, Sendable {
    let installed: Int
    let message: String
    let seen: [String]
    let pending: [PendingWatchEntryDTO]
}

struct BridgeResponse<T: Decodable & Sendable>: Decodable, Sendable {
    let ok: Bool
    let data: T?
    let error: String?
    let browserUrl: String?

    enum CodingKeys: String, CodingKey {
        case ok, data, error
        case browserUrl = "browser_url"
    }
}

struct BridgeError: Error, Sendable {
    let message: String
    let browserURL: String?
}

// MARK: - Subprocess JSON Bridge Client

enum BridgeClient {
    static func resolveExecutableURL() -> URL? {
        if let bundled = Bundle.main.executableURL?
            .deletingLastPathComponent()
            .appendingPathComponent("vortex-mac-bridge"),
            FileManager.default.isExecutableFile(atPath: bundled.path)
        {
            return bundled
        }
        let cwd = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        for rel in ["target/release/vortex-mac-bridge", "target/debug/vortex-mac-bridge"] {
            let candidate = cwd.appendingPathComponent(rel)
            if FileManager.default.isExecutableFile(atPath: candidate.path) {
                return candidate
            }
        }
        return nil
    }

    static func call<T: Decodable & Sendable>(
        _ payload: [String: Any],
        as _: T.Type = T.self
    ) async -> Result<T, BridgeError> {
        guard let binURL = resolveExecutableURL() else {
            return .failure(
                BridgeError(
                    message: "vortex-mac-bridge binary not found next to VortexMac executable",
                    browserURL: nil
                ))
        }
        let inputData: Data
        do {
            inputData = try JSONSerialization.data(withJSONObject: payload, options: [])
        } catch {
            return .failure(
                BridgeError(
                    message: "Failed to encode bridge request: \(error.localizedDescription)",
                    browserURL: nil
                ))
        }

        return await Task.detached(priority: .userInitiated) {
            let proc = Process()
            proc.executableURL = binURL
            proc.environment = ProcessInfo.processInfo.environment

            let inPipe = Pipe()
            let outPipe = Pipe()
            let errPipe = Pipe()
            proc.standardInput = inPipe
            proc.standardOutput = outPipe
            proc.standardError = errPipe

            do {
                try proc.run()
            } catch {
                return .failure(
                    BridgeError(
                        message: "Failed to start vortex-mac-bridge: \(error.localizedDescription)",
                        browserURL: nil
                    ))
            }

            inPipe.fileHandleForWriting.write(inputData)
            try? inPipe.fileHandleForWriting.close()

            let outData = outPipe.fileHandleForReading.readDataToEndOfFile()
            let errData = errPipe.fileHandleForReading.readDataToEndOfFile()
            proc.waitUntilExit()

            if outData.isEmpty {
                let stderrText = String(data: errData, encoding: .utf8)?
                    .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                return .failure(
                    BridgeError(
                        message: stderrText.isEmpty
                            ? "vortex-mac-bridge exited with code \(proc.terminationStatus)"
                            : stderrText,
                        browserURL: nil
                    ))
            }

            do {
                let decoded = try JSONDecoder().decode(BridgeResponse<T>.self, from: outData)
                if decoded.ok, let data = decoded.data {
                    return .success(data)
                }
                return .failure(
                    BridgeError(
                        message: decoded.error ?? "Unknown bridge error",
                        browserURL: decoded.browserUrl
                    ))
            } catch {
                return .failure(
                    BridgeError(
                        message: "Invalid response from bridge: \(error.localizedDescription)",
                        browserURL: nil
                    ))
            }
        }.value
    }
}

// MARK: - App State & View Models

struct DownloadJob: Identifiable, Sendable {
    enum State: Sendable {
        case downloading
        case done(String)
        case freeAccount403(message: String, browserURL: String)
        case failed(String)
    }

    let id = UUID()
    let rawURL: String
    let label: String
    var state: State
}

struct PendingFomodSession: Identifiable {
    let id = UUID()
    let game: String
    let sourcePath: String
    let sourceLabel: String
    let nameOverride: String?
    let stripRoot: Bool
    let config: FomodConfigDTO
    var selected: Set<FomodIndex>
}

struct FomodIndex: Hashable {
    let step: Int
    let group: Int
    let plugin: Int
}

struct ToastBanner: Equatable {
    let isError: Bool
    let message: String
}

struct ModConflictSummary {
    let wins: [ConflictDTO]
    let losesTo: [(path: String, winner: String)]
}

@MainActor
final class AppModel: ObservableObject {
    static let shared = AppModel()

    @Published var rootPath: String = ""
    @Published var apiKeyConfigured: Bool = false
    @Published var prefs: UiPrefs = .defaults
    @Published var games: [GameDTO] = []
    @Published var discovered: [DiscoveredGameDTO] = []

    @Published var selectedGameID: String?
    @Published var selectedModName: String?
    @Published var searchText: String = ""
    @Published var isBusy: Bool = false
    @Published var busyLabel: String = ""

    @Published var toast: ToastBanner?
    @Published var downloads: [DownloadJob] = []

    // Sheets & popovers
    @Published var showAddGameSheet: Bool = false
    @Published var showCustomInstallSheet: Bool = false
    @Published var showPurgeConfirmation: Bool = false
    @Published var showNxmPopover: Bool = false
    @Published var nxmInput: String = ""
    @Published var isDropTargeted: Bool = false
    @Published var apiKeyInput: String = ""
    @Published var pendingFomod: PendingFomodSession?

    // Downloads watcher state
    private var watchDir: String?
    private var watchSeen: [String] = []
    private var watchPending: [PendingWatchEntryDTO] = []
    private var pollTask: Task<Void, Never>?
    private var prefsLoaded = false

    private init() {}

    var selectedGame: GameDTO? {
        guard let id = selectedGameID else { return nil }
        return games.first { $0.id == id }
    }

    var selectedMod: ModDTO? {
        guard let game = selectedGame, let name = selectedModName else { return nil }
        return game.mods.first { $0.name == name }
    }

    var filteredMods: [ModDTO] {
        guard let game = selectedGame else { return [] }
        let q = searchText.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if q.isEmpty { return game.mods }
        return game.mods.filter { $0.name.lowercased().contains(q) }
    }

    func conflictSummary(for modName: String, in game: GameDTO) -> ModConflictSummary? {
        var wins: [ConflictDTO] = []
        var loses: [(String, String)] = []
        for c in game.conflicts {
            guard c.mods.contains(modName) else { continue }
            if c.winner == modName {
                wins.append(c)
            } else {
                loses.append((c.path, c.winner))
            }
        }
        if wins.isEmpty && loses.isEmpty { return nil }
        return ModConflictSummary(wins: wins, losesTo: loses)
    }

    // MARK: Lifecycle & Polling

    func start() {
        Task {
            await refreshSnapshot(initial: true)
            if prefs.watchDownloads {
                await initDownloadsWatcherSnapshot()
            }
            startBackgroundLoops()
        }
    }

    private func startBackgroundLoops() {
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                guard let self, !Task.isCancelled else { break }
                await self.drainExternalNxmQueue()
                if self.prefs.watchDownloads {
                    await self.pollDownloadsOnce()
                }
            }
        }
    }

    func refreshSnapshot(initial: Bool = false) async {
        let res = await BridgeClient.call(["op": "snapshot"], as: SnapshotDTO.self)
        switch res {
        case .success(let snap):
            rootPath = snap.root
            apiKeyConfigured = snap.apiKeyConfigured
            if initial || !prefsLoaded {
                prefs = snap.uiPrefs
                prefsLoaded = true
            }
            games = snap.games
            if let cur = selectedGameID, !games.contains(where: { $0.id == cur }) {
                selectedGameID = games.first?.id
            } else if selectedGameID == nil {
                selectedGameID = games.first?.id
            }
            if let g = selectedGame {
                if let curMod = selectedModName, !g.mods.contains(where: { $0.name == curMod }) {
                    selectedModName = g.mods.first?.name
                } else if selectedModName == nil {
                    selectedModName = g.mods.first?.name
                }
            } else {
                selectedModName = nil
            }
        case .failure(let err):
            setToast(err.message, isError: true)
        }
    }

    func persistPrefs() {
        let current = prefs
        Task {
            let payload: [String: Any] = [
                "op": "save_ui_prefs",
                "prefs": [
                    "default_method": current.defaultMethod,
                    "strip_root": current.stripRoot,
                    "watch_downloads": current.watchDownloads,
                    "inspector_open": current.inspectorOpen,
                ],
            ]
            _ = await BridgeClient.call(payload, as: UiPrefs.self)
        }
    }

    func setWatchDownloads(_ enabled: Bool) {
        prefs.watchDownloads = enabled
        persistPrefs()
        if enabled {
            Task {
                await initDownloadsWatcherSnapshot()
                if let dir = watchDir {
                    setToast("Watching \(dir) for newly downloaded archives", isError: false)
                }
            }
        } else {
            watchSeen.removeAll()
            watchPending.removeAll()
        }
    }

    private func initDownloadsWatcherSnapshot() async {
        let res = await BridgeClient.call(["op": "watch_snapshot"], as: WatchSnapshotDTO.self)
        switch res {
        case .success(let snap):
            watchDir = snap.dir
            watchSeen = snap.seen
            watchPending = []
        case .failure(let err):
            setToast(err.message, isError: true)
            prefs.watchDownloads = false
            persistPrefs()
        }
    }

    private func pollDownloadsOnce() async {
        guard let gameID = selectedGameID else { return }
        if watchDir == nil {
            await initDownloadsWatcherSnapshot()
            return
        }
        let pendingPayload: [[String: Any]] = watchPending.map {
            [
                "path": $0.path,
                "size": $0.size,
                "mtime_secs": $0.mtimeSecs,
                "mtime_nanos": $0.mtimeNanos,
            ]
        }
        var payload: [String: Any] = [
            "op": "watch_poll",
            "game": gameID,
            "strip_root": prefs.stripRoot,
            "deploy_after": false,
            "seen": watchSeen,
            "pending": pendingPayload,
        ]
        if let dir = watchDir {
            payload["dir"] = dir
        }
        let res = await BridgeClient.call(payload, as: WatchPollDTO.self)
        if case .success(let dto) = res {
            watchSeen = dto.seen
            watchPending = dto.pending
            if dto.installed > 0 {
                await refreshSnapshot()
                let msg = dto.message.isEmpty
                    ? "Auto-installed \(dto.installed) archive(s) from ~/Downloads"
                    : dto.message
                setToast(msg, isError: false)
            }
        }
    }

    private func drainExternalNxmQueue() async {
        let res = await BridgeClient.call(["op": "nxm_drain_queue"], as: [String].self)
        if case .success(let urls) = res, !urls.isEmpty {
            for raw in urls {
                enqueueNxm(raw)
            }
        }
    }

    // MARK: Toast Helper

    func setToast(_ message: String, isError: Bool) {
        toast = ToastBanner(isError: isError, message: message)
    }

    // MARK: Game Operations

    func scanSteamGames() {
        runBusy("Scanning Steam games…") { [self] in
            let res = await BridgeClient.call(["op": "scan_games"], as: [DiscoveredGameDTO].self)
            switch res {
            case .success(let items):
                discovered = items
                setToast("Found \(items.count) native macOS Steam game(s)", isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    func addGame(
        name: String,
        target: String,
        domain: String,
        createIfMissing: Bool,
        onSuccess: (() -> Void)? = nil
    ) {
        runBusy("Registering game…") { [self] in
            var payload: [String: Any] = [
                "op": "game_add",
                "name": name,
                "target": target,
                "create_target_if_missing": createIfMissing,
            ]
            let trimmedDom = domain.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedDom.isEmpty {
                payload["domain"] = trimmedDom
            }
            let res = await BridgeClient.call(payload, as: ActionMessageDTO.self)
            switch res {
            case .success(let msg):
                selectedGameID = name.trimmingCharacters(in: .whitespacesAndNewlines)
                await refreshSnapshot()
                if !discovered.isEmpty {
                    let scanRes = await BridgeClient.call(["op": "scan_games"], as: [DiscoveredGameDTO].self)
                    if case .success(let items) = scanRes {
                        discovered = items
                    }
                }
                setToast(msg.message, isError: false)
                onSuccess?()
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    func removeGame(_ gameID: String) {
        runBusy("Removing game…") { [self] in
            let res = await BridgeClient.call(
                ["op": "game_remove", "game": gameID],
                as: ActionMessageDTO.self
            )
            switch res {
            case .success(let msg):
                await refreshSnapshot()
                setToast(msg.message, isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    // MARK: Mod Operations

    func installSource(path: String, nameOverride: String? = nil, stripRoot: Bool? = nil) {
        guard let gameID = selectedGameID else {
            setToast("Select or register a game first", isError: true)
            return
        }
        let effectiveStrip = stripRoot ?? prefs.stripRoot
        let label = URL(fileURLWithPath: path).lastPathComponent

        runBusy("Inspecting \(label)…") { [self] in
            let inspectRes = await BridgeClient.call(
                [
                    "op": "inspect_fomod",
                    "source": path,
                    "strip_root": effectiveStrip,
                ],
                as: FomodInspectDTO.self
            )
            switch inspectRes {
            case .success(let dto):
                if let fomod = dto.fomod, !fomod.steps.isEmpty {
                    var defaults = Set<FomodIndex>()
                    for (si, step) in fomod.steps.enumerated() {
                        for (gi, group) in step.groups.enumerated() {
                            switch group.kind {
                            case "SelectAll":
                                for pi in group.plugins.indices {
                                    defaults.insert(FomodIndex(step: si, group: gi, plugin: pi))
                                }
                            case "SelectExactlyOne", "SelectAtLeastOne":
                                let rec = group.plugins.firstIndex(where: \.recommended) ?? 0
                                if group.plugins.indices.contains(rec) {
                                    defaults.insert(FomodIndex(step: si, group: gi, plugin: rec))
                                }
                            default:
                                for (pi, plugin) in group.plugins.enumerated() where plugin.recommended {
                                    defaults.insert(FomodIndex(step: si, group: gi, plugin: pi))
                                }
                            }
                        }
                    }
                    pendingFomod = PendingFomodSession(
                        game: gameID,
                        sourcePath: path,
                        sourceLabel: label,
                        nameOverride: nameOverride,
                        stripRoot: effectiveStrip,
                        config: fomod,
                        selected: defaults
                    )
                    return
                }
            case .failure(let err):
                setToast(err.message, isError: true)
                return
            }

            await performModInstall(
                game: gameID,
                source: path,
                nameOverride: nameOverride,
                stripRoot: effectiveStrip,
                fomodIndices: nil
            )
        }
    }

    func commitFomodInstall(_ session: PendingFomodSession) {
        pendingFomod = nil
        let sorted = session.selected
            .sorted { ($0.step, $0.group, $0.plugin) < ($1.step, $1.group, $1.plugin) }
            .map { [$0.step, $0.group, $0.plugin] }
        runBusy("Installing \(session.sourceLabel)…") { [self] in
            await performModInstall(
                game: session.game,
                source: session.sourcePath,
                nameOverride: session.nameOverride,
                stripRoot: session.stripRoot,
                fomodIndices: sorted
            )
        }
    }

    private func performModInstall(
        game: String,
        source: String,
        nameOverride: String?,
        stripRoot: Bool,
        fomodIndices: [[Int]]?
    ) async {
        busyLabel = "Installing mod…"
        var payload: [String: Any] = [
            "op": "mod_install",
            "game": game,
            "source": source,
            "strip_root": stripRoot,
        ]
        if let n = nameOverride?.trimmingCharacters(in: .whitespacesAndNewlines), !n.isEmpty {
            payload["name_override"] = n
        }
        if let indices = fomodIndices {
            payload["fomod_selected_indices"] = indices
        }
        let res = await BridgeClient.call(payload, as: ActionMessageDTO.self)
        switch res {
        case .success(let msg):
            await refreshSnapshot()
            if let lastMod = selectedGame?.mods.last?.name {
                selectedModName = lastMod
            }
            setToast(msg.message, isError: false)
        case .failure(let err):
            setToast(err.message, isError: true)
        }
    }

    func setModEnabled(_ modName: String, enabled: Bool) {
        guard let gameID = selectedGameID else { return }
        runBusy("Updating mod…") { [self] in
            let res = await BridgeClient.call(
                [
                    "op": "mod_set_enabled",
                    "game": gameID,
                    "mod_name": modName,
                    "enabled": enabled,
                ],
                as: ActionMessageDTO.self
            )
            switch res {
            case .success(let msg):
                await refreshSnapshot()
                setToast(msg.message, isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    func setModPriority(_ modName: String, priority: Int) {
        guard let gameID = selectedGameID else { return }
        runBusy("Reordering mod…") { [self] in
            let res = await BridgeClient.call(
                [
                    "op": "mod_order",
                    "game": gameID,
                    "mod_name": modName,
                    "priority": priority,
                ],
                as: ActionMessageDTO.self
            )
            switch res {
            case .success(let msg):
                await refreshSnapshot()
                selectedModName = modName
                setToast(msg.message, isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    func moveModAboveWinner(modName: String, winnerName: String) {
        guard let game = selectedGame,
              let winner = game.mods.first(where: { $0.name == winnerName }),
              let loser = game.mods.first(where: { $0.name == modName })
        else { return }
        // In vortex-mac, higher priority wins. Moving loser to winner.priority
        // shifts winner down by 1 and places loser directly above it.
        let targetPriority = loser.priority < winner.priority ? winner.priority : min(game.mods.count, winner.priority + 1)
        setModPriority(modName, priority: targetPriority)
    }

    func reorderMods(from source: IndexSet, to destination: Int) {
        guard let game = selectedGame, let fromIndex = source.first else { return }
        let mod = game.mods[fromIndex]
        let targetIndex = destination > fromIndex ? destination - 1 : destination
        let newPriority = max(1, min(game.mods.count, targetIndex + 1))
        if newPriority != mod.priority {
            setModPriority(mod.name, priority: newPriority)
        }
    }

    func removeMod(_ modName: String) {
        guard let gameID = selectedGameID else { return }
        runBusy("Removing mod…") { [self] in
            let res = await BridgeClient.call(
                ["op": "mod_remove", "game": gameID, "mod_name": modName],
                as: ActionMessageDTO.self
            )
            switch res {
            case .success(let msg):
                await refreshSnapshot()
                setToast(msg.message, isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    // MARK: Deploy, Purge, Auth

    func deploySelectedGame() {
        guard let gameID = selectedGameID else { return }
        let method = prefs.defaultMethod
        runBusy("Deploying \(gameID)…") { [self] in
            let res = await BridgeClient.call(
                ["op": "deploy", "game": gameID, "method": method],
                as: ActionMessageDTO.self
            )
            switch res {
            case .success(let msg):
                await refreshSnapshot()
                setToast(msg.message, isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    func purgeSelectedGame() {
        guard let gameID = selectedGameID else { return }
        runBusy("Purging \(gameID)…") { [self] in
            let res = await BridgeClient.call(
                ["op": "purge", "game": gameID],
                as: ActionMessageDTO.self
            )
            switch res {
            case .success(let msg):
                await refreshSnapshot()
                setToast(msg.message, isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    func saveApiKey(_ key: String) {
        runBusy("Saving API key…") { [self] in
            let res = await BridgeClient.call(
                ["op": "auth_set", "key": key],
                as: ActionMessageDTO.self
            )
            switch res {
            case .success(let msg):
                await refreshSnapshot()
                setToast(msg.message, isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    func clearApiKey() {
        runBusy("Clearing API key…") { [self] in
            let res = await BridgeClient.call(["op": "auth_clear"], as: ActionMessageDTO.self)
            switch res {
            case .success(let msg):
                await refreshSnapshot()
                setToast(msg.message, isError: false)
            case .failure(let err):
                setToast(err.message, isError: true)
            }
        }
    }

    // MARK: NXM Downloads

    func enqueueNxm(_ rawURL: String) {
        let trimmed = rawURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let label = Self.shortNxmLabel(trimmed)
        let job = DownloadJob(rawURL: trimmed, label: label, state: .downloading)
        downloads.insert(job, at: 0)
        if downloads.count > 8 {
            downloads.removeLast()
        }
        let jobID = job.id
        let stripRoot = prefs.stripRoot

        Task { [weak self] in
            let res = await BridgeClient.call(
                [
                    "op": "nxm_handle",
                    "url": trimmed,
                    "strip_root": stripRoot,
                    "deploy_after": false,
                ],
                as: ActionMessageDTO.self
            )
            guard let self else { return }
            if let idx = self.downloads.firstIndex(where: { $0.id == jobID }) {
                switch res {
                case .success(let msg):
                    self.downloads[idx].state = .done(msg.message)
                    await self.refreshSnapshot()
                    self.setToast(msg.message, isError: false)
                case .failure(let err):
                    if let browserURL = err.browserURL {
                        self.downloads[idx].state = .freeAccount403(
                            message: err.message,
                            browserURL: browserURL
                        )
                        self.prefs.inspectorOpen = true
                        self.setToast(
                            "Free Nexus account (403) — click Open on Nexus in the Inspector",
                            isError: true
                        )
                    } else {
                        self.downloads[idx].state = .failed(err.message)
                        self.setToast(err.message, isError: true)
                    }
                }
            }
        }
    }

    private static func shortNxmLabel(_ raw: String) -> String {
        guard let url = URL(string: raw), let host = url.host else { return raw }
        let parts = url.pathComponents.filter { $0 != "/" }
        if parts.count >= 4, parts[0] == "mods", parts[2] == "files" {
            return "\(host) #\(parts[1]) / file #\(parts[3])"
        }
        return host
    }

    // MARK: Native Pickers & Finder

    func pickArchiveAndInstall() {
        let panel = NSOpenPanel()
        panel.title = "Install Mod Archive"
        panel.message = "Select a .zip, .7z, or .rar mod archive"
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        var types: [UTType] = [.zip]
        if let sevenZ = UTType(filenameExtension: "7z") { types.append(sevenZ) }
        if let rar = UTType(filenameExtension: "rar") { types.append(rar) }
        panel.allowedContentTypes = types
        if panel.runModal() == .OK, let url = panel.url {
            installSource(path: url.path)
        }
    }

    func pickFolderAndInstall() {
        let panel = NSOpenPanel()
        panel.title = "Install Mod Folder"
        panel.message = "Select an unpacked mod directory"
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let url = panel.url {
            installSource(path: url.path)
        }
    }

    func revealInFinder(_ path: String) {
        let url = URL(fileURLWithPath: path)
        if FileManager.default.fileExists(atPath: path) {
            NSWorkspace.shared.activateFileViewerSelecting([url])
        } else {
            NSWorkspace.shared.open(url.deletingLastPathComponent())
        }
    }

    private func runBusy(_ label: String, work: @escaping () async -> Void) {
        isBusy = true
        busyLabel = label
        Task {
            await work()
            isBusy = false
            busyLabel = ""
        }
    }
}

// MARK: - macOS App Delegate (nxm:// URL Events)

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate()
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        NSApp.activate()
        for url in urls where url.scheme?.lowercased() == "nxm" {
            AppModel.shared.enqueueNxm(url.absoluteString)
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }
}

// MARK: - App Entry & Menu Commands

@main
struct VortexMacApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @StateObject private var model = AppModel.shared

    var body: some Scene {
        Window("VortexMac", id: "main") {
            MainWorkspaceView(model: model)
                .frame(minWidth: 840, minHeight: 540)
                .onAppear { model.start() }
        }
        .defaultSize(width: 1120, height: 680)
        .commands {
            CommandGroup(after: .newItem) {
                Button("Install Archive…") { model.pickArchiveAndInstall() }
                    .keyboardShortcut("i", modifiers: [.command])
                    .disabled(model.selectedGame == nil)

                Button("Install Folder…") { model.pickFolderAndInstall() }
                    .keyboardShortcut("i", modifiers: [.command, .shift])
                    .disabled(model.selectedGame == nil)

                Button("Install with Custom Name…") { model.showCustomInstallSheet = true }
                    .disabled(model.selectedGame == nil)

                Divider()

                Button("Scan Steam Games") { model.scanSteamGames() }
                    .keyboardShortcut("r", modifiers: [.command])

                Button("Add Game…") { model.showAddGameSheet = true }
                    .keyboardShortcut("n", modifiers: [.command, .shift])
            }

            CommandMenu("Mods") {
                Button("Deploy") { model.deploySelectedGame() }
                    .keyboardShortcut("d", modifiers: [.command])
                    .disabled(model.selectedGame == nil || model.isBusy)

                Button("Purge Deployed Files…") { model.showPurgeConfirmation = true }
                    .disabled(model.selectedGame == nil || model.isBusy)

                Divider()

                Button(model.prefs.inspectorOpen ? "Hide Inspector" : "Show Inspector") {
                    model.prefs.inspectorOpen.toggle()
                    model.persistPrefs()
                }
                .keyboardShortcut("i", modifiers: [.command, .option])
            }
        }

        Settings {
            SettingsView(model: model)
        }
    }
}

// MARK: - Main 3-Pane Workspace (Direction A)

struct MainWorkspaceView: View {
    @ObservedObject var model: AppModel

    var body: some View {
        VStack(spacing: 0) {
            NavigationSplitView {
                SidebarView(model: model)
                    .navigationSplitViewColumnWidth(min: 220, ideal: 250, max: 320)
            } detail: {
                ModListPane(model: model)
                    .inspector(isPresented: $model.prefs.inspectorOpen) {
                        InspectorPane(model: model)
                            .inspectorColumnWidth(min: 260, ideal: 300, max: 370)
                    }
                    .onChange(of: model.prefs.inspectorOpen) { _, _ in
                        model.persistPrefs()
                    }
            }
            .toolbar {
                ToolbarItemGroup(placement: .navigation) {
                    Button {
                        model.scanSteamGames()
                    } label: {
                        Label("Scan Steam", systemImage: "magnifyingglass.circle")
                    }
                    .help("Scan native macOS Steam library")

                    Button {
                        model.showAddGameSheet = true
                    } label: {
                        Label("Add Game", systemImage: "plus.square")
                    }
                    .help("Register a game manually")
                }

                ToolbarItemGroup(placement: .primaryAction) {
                    if model.isBusy {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text(model.busyLabel)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }

                    Menu {
                        Button("Install Archive…") { model.pickArchiveAndInstall() }
                        Button("Install Folder…") { model.pickFolderAndInstall() }
                        Divider()
                        Button("Install with Custom Name…") { model.showCustomInstallSheet = true }
                    } label: {
                        Label("Install", systemImage: "plus.circle")
                    }
                    .disabled(model.selectedGame == nil || model.isBusy)
                    .help("Install a .zip, .7z, .rar archive or mod folder")

                    Button {
                        model.showNxmPopover.toggle()
                    } label: {
                        Label("NXM Link", systemImage: "link.badge.plus")
                    }
                    .popover(isPresented: $model.showNxmPopover, arrowEdge: .bottom) {
                        NxmPopoverView(model: model)
                    }
                    .help("Download a Nexus Mods nxm:// link")

                    Picker("Method", selection: $model.prefs.defaultMethod) {
                        Text("Clone (APFS)").tag("clone")
                        Text("Symlink").tag("symlink")
                    }
                    .pickerStyle(.menu)
                    .frame(width: 126)
                    .onChange(of: model.prefs.defaultMethod) { _, _ in
                        model.persistPrefs()
                    }
                    .help("Deployment method")

                    if model.selectedGame?.pendingDeploy == true {
                        Button {
                            model.deploySelectedGame()
                        } label: {
                            Label("Deploy Changes", systemImage: "arrow.up.doc.fill")
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(model.selectedGame == nil || model.isBusy)
                        .help("Deploy enabled mods and priority order to target folder (⌘D)")
                    } else {
                        Button {
                            model.deploySelectedGame()
                        } label: {
                            Label(
                                model.selectedGame == nil ? "Deploy" : "Deployed",
                                systemImage: model.selectedGame == nil
                                    ? "arrow.up.doc" : "checkmark.circle.fill"
                            )
                        }
                        .disabled(model.selectedGame == nil || model.isBusy)
                        .help("Re-deploy mods to target folder (⌘D)")
                    }

                    Button(role: .destructive) {
                        model.showPurgeConfirmation = true
                    } label: {
                        Label("Purge", systemImage: "trash")
                    }
                    .disabled(
                        model.selectedGame == nil
                            || (model.selectedGame?.deployedCount ?? 0) == 0
                            || model.isBusy
                    )
                    .help("Remove deployed mod files while keeping vanilla game files")

                    Button {
                        model.prefs.inspectorOpen.toggle()
                        model.persistPrefs()
                    } label: {
                        Label("Inspector", systemImage: "sidebar.right")
                    }
                    .help("Toggle Conflict & Mod Inspector (⌥⌘I)")
                }
            }

            if let toast = model.toast {
                ToastBannerView(toast: toast) {
                    model.toast = nil
                }
            }
        }
        .overlay {
            if model.isDropTargeted {
                DropOverlayView(gameName: model.selectedGame?.id)
            }
        }
        .onDrop(of: [.fileURL], isTargeted: $model.isDropTargeted) { providers in
            handleDroppedProviders(providers)
        }
        .sheet(isPresented: $model.showAddGameSheet) {
            AddGameSheet(model: model)
        }
        .sheet(isPresented: $model.showCustomInstallSheet) {
            CustomInstallSheet(model: model)
        }
        .sheet(item: $model.pendingFomod) { session in
            FomodSheet(model: model, initialSession: session)
        }
        .alert("Purge deployed mod files?", isPresented: $model.showPurgeConfirmation) {
            Button("Cancel", role: .cancel) {}
            Button("Purge Deployed Files", role: .destructive) {
                model.purgeSelectedGame()
            }
        } message: {
            if let g = model.selectedGame {
                Text(
                    "Removes \(g.deployedCount) tracked file(s) from \(g.target) and restores any adapter backup. Vanilla game files are never modified."
                )
            }
        }
    }

    private func handleDroppedProviders(_ providers: [NSItemProvider]) -> Bool {
        guard !providers.isEmpty else { return false }
        for provider in providers {
            if provider.canLoadObject(ofClass: URL.self) {
                _ = provider.loadObject(ofClass: URL.self) { url, _ in
                    guard let url, url.isFileURL else { return }
                    Task { @MainActor in
                        model.installSource(path: url.path)
                    }
                }
            }
        }
        return true
    }
}

// MARK: - Left Sidebar

struct SidebarView: View {
    @ObservedObject var model: AppModel

    var body: some View {
        VStack(spacing: 0) {
            List(selection: $model.selectedGameID) {
                Section("Games") {
                    if model.games.isEmpty {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("No games registered")
                                .font(.callout)
                                .foregroundStyle(.secondary)
                            Text("Click Scan Steam or + Add Game in the toolbar.")
                                .font(.caption)
                                .foregroundStyle(.tertiary)
                        }
                        .padding(.vertical, 6)
                    } else {
                        ForEach(model.games) { game in
                            GameSidebarRow(game: game)
                                .tag(game.id)
                                .contextMenu {
                                    Button("Reveal Target in Finder") {
                                        model.revealInFinder(game.target)
                                    }
                                    Divider()
                                    Button("Remove Game", role: .destructive) {
                                        model.removeGame(game.id)
                                    }
                                    .disabled(game.deployedCount > 0)
                                }
                        }
                    }
                }

                if !model.discovered.isEmpty {
                    Section("Discovered on Steam") {
                        ForEach(model.discovered) { dg in
                            HStack(spacing: 8) {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(dg.id)
                                        .font(.callout.weight(.medium))
                                        .lineLimit(1)
                                    Text(dg.domain)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                                Spacer(minLength: 4)
                                if dg.alreadyRegistered {
                                    Text("Added")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                } else {
                                    Button("Register") {
                                        model.addGame(
                                            name: dg.id,
                                            target: dg.target,
                                            domain: dg.domain,
                                            createIfMissing: true
                                        )
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.small)
                                }
                            }
                            .help(dg.target)
                        }
                    }
                }
            }
            .listStyle(.sidebar)

            Divider()

            VStack(alignment: .leading, spacing: 8) {
                Toggle(
                    isOn: Binding(
                        get: { model.prefs.watchDownloads },
                        set: { model.setWatchDownloads($0) }
                    )
                ) {
                    Label("Watch ~/Downloads", systemImage: "arrow.down.circle")
                        .font(.callout)
                }
                .toggleStyle(.switch)
                .controlSize(.small)
                .help("Automatically install newly saved .zip, .7z, or .rar archives from ~/Downloads")

                HStack {
                    Image(systemName: model.apiKeyConfigured ? "key.fill" : "key")
                        .foregroundStyle(model.apiKeyConfigured ? .green : .secondary)
                    Text(model.apiKeyConfigured ? "API Key Set" : "API Key Not Set")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Spacer()
                    SettingsLink {
                        Text("Settings…")
                            .font(.caption)
                    }
                    .buttonStyle(.link)
                }
            }
            .padding(12)
        }
    }
}

struct GameSidebarRow: View {
    let game: GameDTO

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "gamecontroller.fill")
                .foregroundStyle(.secondary)
            VStack(alignment: .leading, spacing: 2) {
                Text(game.id)
                    .font(.body.weight(.medium))
                    .lineLimit(1)
                HStack(spacing: 4) {
                    Text("\(game.enabledCount)/\(game.mods.count) active")
                    if !game.conflicts.isEmpty {
                        Text("• \(game.conflicts.count) conflict\(game.conflicts.count == 1 ? "" : "s")")
                            .foregroundStyle(.orange)
                    }
                }
                .font(.caption)
                .foregroundStyle(.secondary)
            }
            Spacer(minLength: 4)
            Circle()
                .fill(game.pendingDeploy ? Color.orange : Color.green)
                .frame(width: 8, height: 8)
                .help(game.pendingDeploy ? "Pending changes — click Deploy" : "Deployed & synced")
        }
        .padding(.vertical, 2)
    }
}

// MARK: - Center Mod List Pane

struct ModListPane: View {
    @ObservedObject var model: AppModel

    var body: some View {
        Group {
            if let game = model.selectedGame {
                VStack(spacing: 0) {
                    GameHeaderBar(game: game) {
                        model.revealInFinder(game.target)
                    }
                    Divider()

                    if game.mods.isEmpty {
                        ContentUnavailableView {
                            Label("No Mods Installed", systemImage: "shippingbox")
                        } description: {
                            Text(
                                "Drop a .zip, .7z, .rar archive or mod folder onto this window, click Install in the toolbar, or use a Nexus nxm:// link."
                            )
                        } actions: {
                            HStack(spacing: 10) {
                                Button("Install Archive…") { model.pickArchiveAndInstall() }
                                    .buttonStyle(.borderedProminent)
                                Button("Install Folder…") { model.pickFolderAndInstall() }
                                    .buttonStyle(.bordered)
                            }
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else if model.filteredMods.isEmpty {
                        ContentUnavailableView.search(text: model.searchText)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        List(selection: $model.selectedModName) {
                            Section {
                                ForEach(model.filteredMods) { mod in
                                    ModRowView(
                                        mod: mod,
                                        totalMods: game.mods.count,
                                        conflict: model.conflictSummary(for: mod.name, in: game),
                                        onToggle: { enabled in
                                            model.setModEnabled(mod.name, enabled: enabled)
                                        },
                                        onRaise: {
                                            model.setModPriority(mod.name, priority: mod.priority + 1)
                                        },
                                        onLower: {
                                            model.setModPriority(mod.name, priority: mod.priority - 1)
                                        }
                                    )
                                    .tag(mod.name)
                                    .contextMenu {
                                        Button(mod.enabled ? "Disable Mod" : "Enable Mod") {
                                            model.setModEnabled(mod.name, enabled: !mod.enabled)
                                        }
                                        Divider()
                                        Button("Raise Priority") {
                                            model.setModPriority(mod.name, priority: mod.priority + 1)
                                        }
                                        .disabled(mod.priority >= game.mods.count)
                                        Button("Lower Priority") {
                                            model.setModPriority(mod.name, priority: mod.priority - 1)
                                        }
                                        .disabled(mod.priority <= 1)
                                        Button("Move to Top Priority") {
                                            model.setModPriority(mod.name, priority: game.mods.count)
                                        }
                                        .disabled(mod.priority >= game.mods.count)
                                        Divider()
                                        Button("Remove Mod", role: .destructive) {
                                            model.removeMod(mod.name)
                                        }
                                        .disabled(mod.deployedFilesCount > 0)
                                    }
                                }
                                .onMove(
                                    perform: model.searchText.isEmpty
                                        ? { src, dst in model.reorderMods(from: src, to: dst) }
                                        : nil
                                )
                            } header: {
                                HStack {
                                    Text("Priority 1…\(game.mods.count) (higher wins conflicts)")
                                    Spacer()
                                    if model.searchText.isEmpty {
                                        Text("Drag rows to reorder • Drop archives anywhere")
                                    }
                                }
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            }
                        }
                        .listStyle(.inset(alternatesRowBackgrounds: true))
                    }
                }
                .searchable(text: $model.searchText, prompt: "Filter mods")
            } else {
                ContentUnavailableView {
                    Label("Select a Game", systemImage: "gamecontroller")
                } description: {
                    Text("Scan your native macOS Steam library or register a game folder to start managing mods.")
                } actions: {
                    HStack(spacing: 10) {
                        Button("Scan Steam Games") { model.scanSteamGames() }
                            .buttonStyle(.borderedProminent)
                        Button("Add Game…") { model.showAddGameSheet = true }
                            .buttonStyle(.bordered)
                    }
                }
            }
        }
    }
}

struct GameHeaderBar: View {
    let game: GameDTO
    let onReveal: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 8) {
                    Text(game.id)
                        .font(.title3.weight(.semibold))
                    if let dom = game.domain {
                        Text(dom)
                            .font(.caption.monospaced())
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(.quaternary, in: Capsule())
                    }
                    if game.pendingDeploy {
                        Text("Pending Deploy")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(.orange)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(Color.orange.opacity(0.15), in: Capsule())
                    }
                }
                HStack(spacing: 8) {
                    Text("\(game.deployedCount) deployed file\(game.deployedCount == 1 ? "" : "s")")
                    Text("•")
                    Text("\(game.conflicts.count) conflict\(game.conflicts.count == 1 ? "" : "s")")
                        .foregroundStyle(game.conflicts.isEmpty ? Color.secondary : Color.orange)
                    if game.isBg3 {
                        Text("•")
                        Text("BG3 modsettings.lsx managed")
                    }
                }
                .font(.caption)
                .foregroundStyle(.secondary)
            }
            Spacer()
            Button {
                onReveal()
            } label: {
                Label("Reveal Folder", systemImage: "folder")
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
    }
}

struct ModRowView: View {
    let mod: ModDTO
    let totalMods: Int
    let conflict: ModConflictSummary?
    let onToggle: (Bool) -> Void
    let onRaise: () -> Void
    let onLower: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Text("\(mod.priority)")
                .font(.callout.monospacedDigit())
                .foregroundStyle(.secondary)
                .frame(width: 24, alignment: .trailing)

            Toggle(
                "",
                isOn: Binding(
                    get: { mod.enabled },
                    set: { onToggle($0) }
                )
            )
            .labelsHidden()
            .toggleStyle(.checkbox)

            VStack(alignment: .leading, spacing: 2) {
                Text(mod.name)
                    .font(.body.weight(mod.enabled ? .medium : .regular))
                    .foregroundStyle(mod.enabled ? .primary : .secondary)
                    .strikethrough(!mod.enabled, color: .secondary)
                    .lineLimit(1)

                HStack(spacing: 6) {
                    Text("\(mod.stagedFiles.count) file\(mod.stagedFiles.count == 1 ? "" : "s")")
                    Text("•")
                    Text(formatBytes(mod.totalBytes))
                    Text("•")
                    if mod.deployedFilesCount > 0 {
                        Label("Deployed", systemImage: "checkmark.circle.fill")
                            .foregroundStyle(.green)
                    } else {
                        Text("Staged")
                    }
                }
                .font(.caption)
                .foregroundStyle(.secondary)
            }

            Spacer(minLength: 8)

            if mod.enabled, let conflict {
                if let firstLoss = conflict.losesTo.first {
                    let uniqueWinners = Array(Set(conflict.losesTo.map(\.winner))).sorted()
                    let label = uniqueWinners.count == 1
                        ? "Overwritten by \(firstLoss.winner)"
                        : "Overwritten by \(uniqueWinners.count) mods"
                    Text(label)
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.orange)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color.orange.opacity(0.14), in: Capsule())
                        .lineLimit(1)
                } else if !conflict.wins.isEmpty {
                    Text("Wins \(conflict.wins.count)")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.green)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color.green.opacity(0.14), in: Capsule())
                }
            }

            HStack(spacing: 2) {
                Button {
                    onRaise()
                } label: {
                    Image(systemName: "arrow.up")
                }
                .buttonStyle(.borderless)
                .disabled(mod.priority >= totalMods)
                .help("Raise priority (wins conflicts)")

                Button {
                    onLower()
                } label: {
                    Image(systemName: "arrow.down")
                }
                .buttonStyle(.borderless)
                .disabled(mod.priority <= 1)
                .help("Lower priority")
            }
        }
        .padding(.vertical, 3)
    }
}

// MARK: - Right Inspector Pane (Conflicts + Mod Details + Downloads + Game Folder)

struct InspectorPane: View {
    @ObservedObject var model: AppModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let game = model.selectedGame, let mod = model.selectedMod {
                    selectedModSection(mod: mod, game: game)
                    Divider()
                } else {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("Inspector")
                            .font(.headline)
                        Text("Select a mod to inspect conflicting files, staged paths, and resolve priority.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Divider()
                }

                if !model.downloads.isEmpty {
                    downloadsSection
                    Divider()
                }

                if let game = model.selectedGame {
                    gameFolderSection(game: game)
                }
            }
            .padding(14)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    @ViewBuilder
    private func selectedModSection(mod: ModDTO, game: GameDTO) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("SELECTED MOD")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.secondary)
                    Text(mod.name)
                        .font(.headline)
                        .textSelection(.enabled)
                    Text("Priority #\(mod.priority) • \(formatBytes(mod.totalBytes)) • \(mod.stagedFiles.count) file(s)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button(role: .destructive) {
                    model.removeMod(mod.name)
                } label: {
                    Image(systemName: "trash")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(mod.deployedFilesCount > 0 || model.isBusy)
                .help(
                    mod.deployedFilesCount > 0
                        ? "Purge or re-deploy before removing this mod"
                        : "Remove mod from staging"
                )
            }

            // Conflict Resolution Card
            VStack(alignment: .leading, spacing: 8) {
                Text("CONFLICTS")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)

                if let summary = model.conflictSummary(for: mod.name, in: game) {
                    let uniqueWinners = Array(Set(summary.losesTo.map(\.winner))).sorted()
                    ForEach(uniqueWinners, id: \.self) { winner in
                        let paths = summary.losesTo.filter { $0.winner == winner }.map(\.path)
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Image(systemName: "exclamationmark.triangle.fill")
                                    .foregroundStyle(.orange)
                                Text("Overwritten by \(winner)")
                                    .font(.caption.weight(.semibold))
                            }
                            ForEach(paths.prefix(6), id: \.self) { path in
                                Text(path)
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                                    .textSelection(.enabled)
                            }
                            if paths.count > 6 {
                                Text("+\(paths.count - 6) more conflicting file(s)")
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                            Button {
                                model.moveModAboveWinner(modName: mod.name, winnerName: winner)
                            } label: {
                                Label("Move Above \(winner)", systemImage: "arrow.up.to.line")
                                    .frame(maxWidth: .infinity)
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                            .disabled(model.isBusy)
                        }
                        .padding(10)
                        .background(Color.orange.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
                        .overlay(
                            RoundedRectangle(cornerRadius: 8)
                                .strokeBorder(Color.orange.opacity(0.28), lineWidth: 1)
                        )
                    }

                    if !summary.wins.isEmpty {
                        VStack(alignment: .leading, spacing: 4) {
                            Label(
                                "Wins \(summary.wins.count) conflicting file\(summary.wins.count == 1 ? "" : "s")",
                                systemImage: "checkmark.shield.fill"
                            )
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.green)

                            ForEach(summary.wins.prefix(6)) { entry in
                                let others = entry.mods.filter { $0 != mod.name }.joined(separator: ", ")
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(entry.path)
                                        .font(.caption.monospaced())
                                    Text("Overrides: \(others)")
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        .padding(10)
                        .background(Color.green.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
                    }
                } else {
                    Text(
                        mod.enabled
                            ? "No file conflicts with other enabled mods."
                            : "Enable this mod to check for file conflicts."
                    )
                    .font(.caption)
                    .foregroundStyle(.secondary)
                }
            }

            // Staged Files List
            VStack(alignment: .leading, spacing: 6) {
                Text("STAGED FILES (\(mod.stagedFiles.count))")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                if mod.stagedFiles.isEmpty {
                    Text("No files staged.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else {
                    VStack(alignment: .leading, spacing: 3) {
                        ForEach(mod.stagedFiles.prefix(40), id: \.self) { file in
                            Text(file)
                                .font(.caption.monospaced())
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .help(file)
                        }
                        if mod.stagedFiles.count > 40 {
                            Text("+\(mod.stagedFiles.count - 40) more files…")
                                .font(.caption2)
                                .foregroundStyle(.tertiary)
                        }
                    }
                }
            }
        }
    }

    private var downloadsSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("NXM DOWNLOADS")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                Button("Clear") {
                    model.downloads.removeAll {
                        if case .downloading = $0.state { return false }
                        return true
                    }
                }
                .buttonStyle(.link)
                .font(.caption)
            }

            ForEach(model.downloads) { job in
                VStack(alignment: .leading, spacing: 6) {
                    Text(job.label)
                        .font(.caption.weight(.semibold))
                        .lineLimit(1)

                    switch job.state {
                    case .downloading:
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("Downloading from Nexus…")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    case .done(let msg):
                        Label(msg, systemImage: "checkmark.circle.fill")
                            .font(.caption)
                            .foregroundStyle(.green)
                    case .freeAccount403(_, let browserURL):
                        Text(
                            "Free Nexus account (403): download in your browser; Watch ~/Downloads auto-installs it once saved."
                        )
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        HStack(spacing: 6) {
                            Button("Open on Nexus") {
                                if let url = URL(string: browserURL) {
                                    NSWorkspace.shared.open(url)
                                }
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)

                            if !model.prefs.watchDownloads {
                                Button("Watch ~/Downloads") {
                                    model.setWatchDownloads(true)
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.small)
                            }
                        }
                    case .failed(let err):
                        Text(err)
                            .font(.caption)
                            .foregroundStyle(.red)
                    }
                }
                .padding(9)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 8))
            }
        }
    }

    private func gameFolderSection(game: GameDTO) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("GAME TARGET FOLDER")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                Button("Reveal") {
                    model.revealInFinder(game.target)
                }
                .buttonStyle(.link)
                .font(.caption)
            }
            Text(game.target)
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
            if game.isBg3 {
                Label(
                    "BG3 modsettings.lsx is synced on deploy and restored on purge.",
                    systemImage: "sparkles"
                )
                .font(.caption)
                .foregroundStyle(.secondary)
            }
        }
    }
}

// MARK: - Popover, Sheets, Settings & Overlays

struct NxmPopoverView: View {
    @ObservedObject var model: AppModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Download from Nexus Mods")
                .font(.headline)
            TextField("nxm://baldursgate3/mods/…/files/…", text: $model.nxmInput)
                .textFieldStyle(.roundedBorder)
                .frame(width: 320)
                .onSubmit { submit() }

            Toggle("Strip single top-level folder inside archive", isOn: $model.prefs.stripRoot)
                .font(.caption)
                .onChange(of: model.prefs.stripRoot) { _, _ in
                    model.persistPrefs()
                }

            HStack {
                Spacer()
                Button("Cancel") { model.showNxmPopover = false }
                Button("Download") { submit() }
                    .buttonStyle(.borderedProminent)
                    .disabled(model.nxmInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(14)
    }

    private func submit() {
        let url = model.nxmInput
        model.nxmInput = ""
        model.showNxmPopover = false
        model.enqueueNxm(url)
    }
}

@MainActor
final class AddGameDraft: ObservableObject {
    @Published var name = ""
    @Published var target = ""
    @Published var domain = ""
    @Published var createIfMissing = false
}

struct AddGameSheet: View {
    @ObservedObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @StateObject private var draft = AddGameDraft()

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Register Game")
                .font(.title3.weight(.semibold))

            Form {
                TextField("Game Name", text: $draft.name, prompt: Text("e.g. baldursgate3"))
                HStack {
                    TextField("Target Directory", text: $draft.target, prompt: Text("/path/to/Mods"))
                    Button("Browse…") {
                        let panel = NSOpenPanel()
                        panel.canChooseFiles = false
                        panel.canChooseDirectories = true
                        panel.canCreateDirectories = true
                        if panel.runModal() == .OK, let url = panel.url {
                            draft.target = url.path
                        }
                    }
                }
                TextField("Nexus Domain (optional)", text: $draft.domain, prompt: Text("e.g. baldursgate3"))
                Toggle("Create target folder if it does not exist", isOn: $draft.createIfMissing)
            }
            .formStyle(.grouped)

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Add Game") {
                    model.addGame(
                        name: draft.name,
                        target: draft.target,
                        domain: draft.domain,
                        createIfMissing: draft.createIfMissing
                    ) {
                        dismiss()
                    }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(
                    draft.name.trimmingCharacters(in: .whitespaces).isEmpty
                        || draft.target.trimmingCharacters(in: .whitespaces).isEmpty
                )
            }
        }
        .padding(18)
        .frame(width: 480)
    }
}

@MainActor
final class CustomInstallDraft: ObservableObject {
    @Published var sourcePath = ""
    @Published var customName = ""
    @Published var stripRoot = true
}

struct CustomInstallSheet: View {
    @ObservedObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @StateObject private var draft = CustomInstallDraft()

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Install Mod")
                .font(.title3.weight(.semibold))

            Form {
                HStack {
                    TextField("Archive or Folder", text: $draft.sourcePath, prompt: Text("Choose .zip, .7z, .rar, or folder"))
                    Button("Choose…") {
                        let panel = NSOpenPanel()
                        panel.canChooseFiles = true
                        panel.canChooseDirectories = true
                        if panel.runModal() == .OK, let url = panel.url {
                            draft.sourcePath = url.path
                        }
                    }
                }
                TextField("Custom Name (optional)", text: $draft.customName, prompt: Text("Defaults to archive/folder name"))
                Toggle("Strip single top-level wrapper folder", isOn: $draft.stripRoot)
            }
            .formStyle(.grouped)

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Install") {
                    let path = draft.sourcePath.trimmingCharacters(in: .whitespacesAndNewlines)
                    let name = draft.customName.trimmingCharacters(in: .whitespacesAndNewlines)
                    dismiss()
                    model.installSource(
                        path: path,
                        nameOverride: name.isEmpty ? nil : name,
                        stripRoot: draft.stripRoot
                    )
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(draft.sourcePath.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
        .padding(18)
        .frame(width: 480)
        .onAppear { draft.stripRoot = model.prefs.stripRoot }
    }
}

@MainActor
final class FomodSelectionStore: ObservableObject {
    @Published var selected: Set<FomodIndex>
    init(_ initial: Set<FomodIndex>) {
        self.selected = initial
    }
}

struct FomodSheet: View {
    @ObservedObject var model: AppModel
    let initialSession: PendingFomodSession
    @StateObject private var selection: FomodSelectionStore
    @Environment(\.dismiss) private var dismiss

    init(model: AppModel, initialSession: PendingFomodSession) {
        self.model = model
        self.initialSession = initialSession
        _selection = StateObject(wrappedValue: FomodSelectionStore(initialSession.selected))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text("FOMOD Installer")
                    .font(.title3.weight(.semibold))
                Text(initialSession.sourceLabel)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    ForEach(Array(initialSession.config.steps.enumerated()), id: \.offset) { si, step in
                        VStack(alignment: .leading, spacing: 10) {
                            if !step.name.isEmpty {
                                Text(step.name)
                                    .font(.headline)
                            }
                            ForEach(Array(step.groups.enumerated()), id: \.offset) { gi, group in
                                FomodGroupView(
                                    stepIndex: si,
                                    groupIndex: gi,
                                    group: group,
                                    selected: $selection.selected
                                )
                            }
                        }
                    }
                }
                .padding(.vertical, 4)
            }
            .frame(maxHeight: 380)

            Divider()

            HStack {
                if let missing = firstInvalidGroupMessage() {
                    Text(missing)
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
                Spacer()
                Button("Cancel") {
                    model.pendingFomod = nil
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)

                Button("Install Selected") {
                    var committed = initialSession
                    committed.selected = selection.selected
                    model.commitFomodInstall(committed)
                    dismiss()
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(firstInvalidGroupMessage() != nil)
            }
        }
        .padding(18)
        .frame(width: 540)
    }

    private func firstInvalidGroupMessage() -> String? {
        for (si, step) in initialSession.config.steps.enumerated() {
            for (gi, group) in step.groups.enumerated() {
                if group.kind == "SelectExactlyOne" || group.kind == "SelectAtLeastOne" {
                    let count = group.plugins.indices.filter { pi in
                        selection.selected.contains(FomodIndex(step: si, group: gi, plugin: pi))
                    }.count
                    if count == 0 && !group.plugins.isEmpty {
                        return "Select an option in \"\(group.name)\""
                    }
                }
            }
        }
        return nil
    }
}

struct FomodGroupView: View {
    let stepIndex: Int
    let groupIndex: Int
    let group: FomodGroupDTO
    @Binding var selected: Set<FomodIndex>

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(group.name)
                    .font(.subheadline.weight(.semibold))
                Text(group.kind)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }

            ForEach(Array(group.plugins.enumerated()), id: \.offset) { pi, plugin in
                let idx = FomodIndex(step: stepIndex, group: groupIndex, plugin: pi)
                let isSelected = selected.contains(idx)

                Button {
                    togglePlugin(idx)
                } label: {
                    HStack(alignment: .top, spacing: 8) {
                        Image(systemName: iconName(isSelected: isSelected))
                            .foregroundStyle(isSelected ? Color.accentColor : .secondary)
                            .padding(.top, 2)
                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 6) {
                                Text(plugin.name)
                                    .font(.callout.weight(.medium))
                                if plugin.recommended {
                                    Text("Recommended")
                                        .font(.caption2)
                                        .foregroundStyle(.green)
                                }
                            }
                            if !plugin.description.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                                Text(plugin.description)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        Spacer(minLength: 0)
                    }
                    .padding(8)
                    .background(
                        isSelected ? Color.accentColor.opacity(0.10) : Color.secondary.opacity(0.06),
                        in: RoundedRectangle(cornerRadius: 7)
                    )
                }
                .buttonStyle(.plain)
                .disabled(group.kind == "SelectAll")
            }
        }
    }

    private func iconName(isSelected: Bool) -> String {
        if group.kind == "SelectExactlyOne" || group.kind == "SelectAtMostOne" {
            return isSelected ? "largecircle.fill.circle" : "circle"
        }
        return isSelected ? "checkmark.square.fill" : "square"
    }

    private func togglePlugin(_ idx: FomodIndex) {
        switch group.kind {
        case "SelectAll":
            break
        case "SelectExactlyOne":
            clearGroup()
            selected.insert(idx)
        case "SelectAtMostOne":
            let wasSelected = selected.contains(idx)
            clearGroup()
            if !wasSelected { selected.insert(idx) }
        default:
            if selected.contains(idx) {
                selected.remove(idx)
            } else {
                selected.insert(idx)
            }
        }
    }

    private func clearGroup() {
        for pi in group.plugins.indices {
            selected.remove(FomodIndex(step: stepIndex, group: groupIndex, plugin: pi))
        }
    }
}

struct SettingsView: View {
    @ObservedObject var model: AppModel

    var body: some View {
        Form {
            Section("Nexus Mods API Key") {
                HStack {
                    Text("Status")
                    Spacer()
                    Text(model.apiKeyConfigured ? "Configured (0600 auth.key)" : "Not Configured")
                        .foregroundStyle(model.apiKeyConfigured ? .green : .secondary)
                }
                HStack {
                    SecureField("Paste personal Nexus API key", text: $model.apiKeyInput)
                    Button("Save") {
                        let key = model.apiKeyInput.trimmingCharacters(in: .whitespacesAndNewlines)
                        model.apiKeyInput = ""
                        if !key.isEmpty { model.saveApiKey(key) }
                    }
                    .disabled(model.apiKeyInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)

                    Button("Clear", role: .destructive) {
                        model.clearApiKey()
                    }
                    .disabled(!model.apiKeyConfigured)
                }
            }

            Section("Deployment & Archives") {
                Picker("Default Deploy Method", selection: $model.prefs.defaultMethod) {
                    Text("Clone (APFS copy-on-write)").tag("clone")
                    Text("Symlink (zero copy)").tag("symlink")
                }
                .onChange(of: model.prefs.defaultMethod) { _, _ in model.persistPrefs() }

                Toggle("Strip single top-level wrapper folder on install", isOn: $model.prefs.stripRoot)
                    .onChange(of: model.prefs.stripRoot) { _, _ in model.persistPrefs() }

                Toggle(
                    "Auto-install newly downloaded archives from ~/Downloads",
                    isOn: Binding(
                        get: { model.prefs.watchDownloads },
                        set: { model.setWatchDownloads($0) }
                    )
                )
            }

            Section("Storage") {
                HStack {
                    Text(model.rootPath)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer()
                    Button("Reveal in Finder") {
                        model.revealInFinder(model.rootPath)
                    }
                    .disabled(model.rootPath.isEmpty)
                }
            }
        }
        .formStyle(.grouped)
        .frame(width: 500, height: 340)
    }
}

struct DropOverlayView: View {
    let gameName: String?

    var body: some View {
        ZStack {
            Color.accentColor.opacity(0.18)
                .ignoresSafeArea()
            VStack(spacing: 10) {
                Image(systemName: "arrow.down.doc.fill")
                    .font(.system(size: 40))
                    .foregroundStyle(Color.accentColor)
                Text(
                    gameName.map { "Drop archive or folder to install into \($0)" }
                        ?? "Select a game first to install dropped mods"
                )
                .font(.title3.weight(.semibold))
            }
            .padding(28)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
            .overlay(
                RoundedRectangle(cornerRadius: 16)
                    .strokeBorder(Color.accentColor, style: StrokeStyle(lineWidth: 2, dash: [8, 6]))
            )
        }
        .allowsHitTesting(false)
    }
}

struct ToastBannerView: View {
    let toast: ToastBanner
    let onDismiss: () -> Void

    var body: some View {
        HStack(spacing: 8) {
            Image(
                systemName: toast.isError
                    ? "exclamationmark.triangle.fill" : "checkmark.circle.fill"
            )
            .foregroundStyle(toast.isError ? .red : .green)

            Text(toast.message)
                .font(.caption)
                .lineLimit(2)
                .textSelection(.enabled)

            Spacer()

            Button("Dismiss") { onDismiss() }
                .buttonStyle(.link)
                .font(.caption)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(
            toast.isError ? Color.red.opacity(0.10) : Color.green.opacity(0.10)
        )
        .overlay(alignment: .top) { Divider() }
    }
}

private func formatBytes(_ bytes: UInt64) -> String {
    let formatter = ByteCountFormatter()
    formatter.countStyle = .file
    return formatter.string(fromByteCount: Int64(min(bytes, UInt64(Int64.max))))
}
