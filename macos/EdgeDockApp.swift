import Cocoa
import WebKit

/// Takes the click that also brings the window forward, so a bookmark opens on the first
/// click even while another app is in front.
final class FirstMouseWebView: WKWebView {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

final class FloatingPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}

/// Drawn while a bookmark is dragged sideways: an outline of the rail that follows the
/// pointer, and once past the middle of the screen a dashed spot where it will land.
final class SideDragView: NSView {
    var ghost: NSRect = .zero
    var slot: NSRect?
    var slotLabel = ""
    var light = false
    override var isFlipped: Bool { false }
    override func draw(_ dirtyRect: NSRect) {
        NSColor.clear.set()
        dirtyRect.fill()
        let blue = NSColor(red: 0.04, green: 0.52, blue: 1, alpha: 1)
        if let slot {
            let p = NSBezierPath(roundedRect: slot.insetBy(dx: 1, dy: 1), xRadius: 12, yRadius: 12)
            blue.withAlphaComponent(0.13).setFill()
            p.fill()
            p.lineWidth = 2
            p.setLineDash([7, 5], count: 2, phase: 0)
            blue.setStroke()
            p.stroke()
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 12, weight: .semibold),
                .foregroundColor: NSColor.white,
            ]
            // One character per line, top to bottom, on a blue chip.
            let chars = slotLabel.map { String($0) }
            let lineH: CGFloat = 16
            let chipH = CGFloat(chars.count) * lineH + 14
            let chip = NSRect(x: slot.midX - 13, y: slot.midY - chipH / 2, width: 26, height: chipH)
            blue.setFill()
            NSBezierPath(roundedRect: chip, xRadius: 8, yRadius: 8).fill()
            for (i, c) in chars.enumerated() {
                let str = NSAttributedString(string: c, attributes: attrs)
                let size = str.size()
                str.draw(at: NSPoint(x: chip.midX - size.width / 2, y: chip.maxY - 7 - lineH * CGFloat(i + 1) + (lineH - size.height) / 2))
            }
        }
        if ghost.width > 0 {
            let p = NSBezierPath(roundedRect: ghost.insetBy(dx: 0.75, dy: 0.75), xRadius: 12, yRadius: 12)
            let ink = light ? NSColor.black : NSColor.white
            (light ? NSColor.black.withAlphaComponent(0.05) : NSColor.white.withAlphaComponent(0.1)).setFill()
            p.fill()
            p.lineWidth = 1.5
            ink.withAlphaComponent(slot == nil ? 0.55 : 0.3).setStroke()
            p.stroke()
        }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, WKScriptMessageHandler, WKNavigationDelegate, WKDownloadDelegate {
    /// A downloaded app: no project checkout around it. The page and the backend ride in the
    /// bundle, the data lives in Application Support, and the backend picks a free port.
    private let isBundled = Bundle.main.infoDictionary?["EdgeDockProjectDir"] == nil
    private let bundledDataDir: URL = {
        let support = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support")
        let dir = support.appendingPathComponent("EdgeDock")
        // Called VibePlan Studio before: its data comes along once.
        let old = support.appendingPathComponent("VibePlan Studio")
        if !FileManager.default.fileExists(atPath: dir.path), FileManager.default.fileExists(atPath: old.path) {
            try? FileManager.default.moveItem(at: old, to: dir)
        }
        return dir
    }()
    /// A staged build runs beside the everyday one on a port and data file of its own.
    private var _port: Int = (Bundle.main.infoDictionary?["EdgeDockPort"] as? Int) ?? 3456
    private let portLock = NSLock()
    /// Set from the backend queue, read on the main thread.
    private var port: Int {
        get { portLock.lock(); defer { portLock.unlock() }; return _port }
        set { portLock.lock(); _port = newValue; portLock.unlock() }
    }
    private var baseUrl: URL { URL(string: "http://127.0.0.1:\(port)/?desktop=1")! }
    private var healthUrl: URL { URL(string: "http://127.0.0.1:\(port)/api/state")! }

    /// The port the bundled backend wrote down when it started.
    private func readPortFile() -> Int? {
        let url = bundledDataDir.appendingPathComponent("edgedock.port")
        guard let text = try? String(contentsOf: url, encoding: .utf8),
              let p = Int(text.trimmingCharacters(in: .whitespacesAndNewlines)), p > 0 else { return nil }
        return p
    }
    /// The backend holds the other end: when this app goes away, crash included, the pipe
    /// closes and the backend exits with it.
    private var backendLifeline: Pipe?

    private var webView: WKWebView!
    private var floatingPanel: FloatingPanel!
    private var studioWindow: NSWindow!
    private var statusItem: NSStatusItem!
    private var backendProcess: Process?
    private var hitTestTimer: Timer?
    private var outsideClickMonitor: Any?
    /// The button went down on another app's window or the desktop while a bookmark was open.
    private var pressedOutside = false
    private var watchdogTimer: DispatchSourceTimer?
    private let watchdogQueue = DispatchQueue(label: "com.edgedock.studio.watchdog")
    private var watchdogMisses = 0

    private var currentLayoutMode = "dock"
    private var currentDockState = "peek"
    private var currentDockSide = "right"
    private var currentHasModal = false
    /// Boxes the page is really drawing, in web-view points from its top-left corner.
    private var currentRects: [NSRect] = []
    /// Left and right corner radius of each box, for the frosted backing behind it.
    private var currentRadii: [(CGFloat, CGFloat)] = []
    private var currentTone = "dark"
    private var blurViews: [NSVisualEffectView] = []
    private var blurMaskKeys: [String] = []
    /// Holds the frosted backing with the web view on top of it.
    private var floatingContainer: NSView!
    private var lastReportedPointer: NSPoint?
    /// Moving the rail to the other side: the see-through window that draws the outline,
    /// the rail's size, and whether letting go now switches sides.
    private var sideDragWindow: NSPanel?
    private var sideDragView: SideDragView?
    private var sideDragRail: NSRect?
    private var sideDragArmed = false

    private let voice = VoiceInput()

    func applicationDidFinishLaunching(_ notification: Notification) {
        voice.onEvent = { [weak self] state, text, provider, message in
            let payload: [String: String] = ["state": state, "text": text, "provider": provider, "message": message]
            guard let self,
                  let data = try? JSONSerialization.data(withJSONObject: payload),
                  let json = String(data: data, encoding: .utf8) else { return }
            self.webView.evaluateJavaScript("window.__edgedockVoice && window.__edgedockVoice(\(json));", completionHandler: nil)
        }
        NSApp.setActivationPolicy(.regular)
        clearQuarantineIfInstalled()
        setupMainMenu()
        setupStatusBar()
        setupWebView()
        setupWindows()
        startHitTestTimer()
        startOutsideClickMonitor()
        startUpdateReminder()

        ensureBackendRunning { [weak self] in
            DispatchQueue.main.async {
                guard let self else { return }
                self.webView.load(URLRequest(url: self.baseUrl))
                self.showFloatingPanel(activate: true)
                self.startBackendWatchdog()
                // First run of a build: explain and ask for the permissions. First run of a
                // downloaded app: then offer to hook up the AI tools once.
                if self.isBundled && self.isInstalled {
                    DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) {
                        self.permissions.offerIfNew { self.offerConnectOnce() }
                    }
                } else if self.isBundled {
                    DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { self.offerConnectOnce() }
                }
            }
        }
    }

    // MARK: - New version reminder

    private let updates = UpdateChecker(current: (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String) ?? "0")
    private var updateTimer: Timer?
    private var updateItem: NSMenuItem?
    private var skipUpdateItem: NSMenuItem?
    private var updateSeparator: NSMenuItem?
    private var updateReminderItem: NSMenuItem?
    private var updateDot: NSView?

    /// Looks for a newer release once a day. It shows as a dot on the menu bar icon and a line
    /// in its menu, never as a window. Only for the installed app, not a development build.
    private func startUpdateReminder() {
        showPendingUpdate()
        guard isBundled else { return }
        let look = { [weak self] in
            self?.updates.checkIfDue { self?.showPendingUpdate() }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 10) { look() }
        updateTimer = Timer.scheduledTimer(withTimeInterval: 60 * 60, repeats: true) { _ in look() }
    }

    private func showPendingUpdate() {
        let version = updates.pending
        updateItem?.title = L("有新版本 \(version ?? "") · 去下载", "Version \(version ?? "") is available · Download")
        for item in [updateItem, skipUpdateItem, updateSeparator] { item?.isHidden = version == nil }
        updateDot?.isHidden = version == nil
        statusItem.button?.toolTip = version.map { L("EdgeDock 有新版本 \($0)", "EdgeDock \($0) is available") }
        updateReminderItem?.state = updates.enabled ? .on : .off
    }

    @objc private func openUpdatePage() {
        if let version = updates.pending { NSWorkspace.shared.open(UpdateChecker.page(for: version)) }
    }

    @objc private func skipUpdate() {
        if let version = updates.pending { updates.skip(version) }
        showPendingUpdate()
    }

    @objc private func toggleUpdateReminder() {
        updates.enabled.toggle()
        showPendingUpdate()
        updates.checkIfDue { [weak self] in self?.showPendingUpdate() }
    }

    // MARK: - Hooking up the AI tools

    private let permissions = PermissionGuide()

    /// Not a copy still inside the disk image or a temporary (translocated) copy.
    private var isInstalled: Bool {
        let path = Bundle.main.bundleURL.path
        return !path.hasPrefix("/Volumes/") && !path.contains("/AppTranslocation/")
    }

    private func offerConnectOnce() {
        if !UserDefaults.standard.bool(forKey: connectOfferedKey) { connectTools() }
    }

    @objc private func showPermissions() { permissions.show() }

    /// The user already allowed this app to open. Clearing the download mark on the bundle lets
    /// Claude Code / Codex start its `edgedock` without macOS stopping them a second time. Not
    /// for a copy still inside the disk image or a temporary (translocated) copy.
    private func clearQuarantineIfInstalled() {
        let path = Bundle.main.bundleURL.path
        guard isBundled, isInstalled else { return }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/xattr")
        proc.arguments = ["-dr", "com.apple.quarantine", path]
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        try? proc.run()
    }

    /// Runs `edgedock connect --json` (with `--check`, only looks); nil if it could not run.
    private func runConnect(check: Bool) -> [String: Any]? {
        let info = Bundle.main.infoDictionary ?? [:]
        let candidates = [Bundle.main.url(forAuxiliaryExecutable: "edgedock")?.path, info["EdgeDockBackendBin"] as? String]
            .compactMap { $0 }
        guard let bin = candidates.first(where: { FileManager.default.isExecutableFile(atPath: $0) }) else { return nil }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: bin)
        proc.arguments = check ? ["connect", "--json", "--check"] : ["connect", "--json"]
        var env = ProcessInfo.processInfo.environment
        env["EDGEDOCK_LANG"] = appLangIsEnglish() ? "en" : "zh"
        proc.environment = env
        let out = Pipe()
        proc.standardOutput = out
        proc.standardError = FileHandle.nullDevice
        do { try proc.run() } catch { return nil }
        let data = out.fileHandleForReading.readDataToEndOfFile()
        proc.waitUntilExit()
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }

    /// Set once the user has answered the offer (or there was nothing to hook up), so a first
    /// run from the disk image, which cannot connect yet, offers it again later.
    private let connectOfferedKey = "edgedockConnectOffered"
    // Whether the rail tucks into the screen edge while the pointer is away. On unless turned off.
    private let autoTuckKey = "edgedockAutoTuck"
    private var autoTuckItem: NSMenuItem?
    private var autoTuckOn: Bool { UserDefaults.standard.object(forKey: autoTuckKey) as? Bool ?? true }

    @objc private func connectTools() {
        NSApp.activate(ignoringOtherApps: true)
        guard let found = runConnect(check: true) else {
            showAlert(L("接入 AI 编程工具", "Connect AI coding tools"), L("找不到 EdgeDock 的后台程序，请重新安装 App。", "EdgeDock's background helper is missing. Please reinstall the app."))
            return
        }
        let tools = (found["tools"] as? [[String: Any]]) ?? []
        let installed = tools.filter { ($0["installed"] as? Bool) == true }
        if let warning = found["warning"] as? String {
            showAlert(L("接入 AI 编程工具", "Connect AI coding tools"), warning)
            return
        }
        if installed.isEmpty {
            UserDefaults.standard.set(true, forKey: connectOfferedKey)
            showAlert(L("接入 AI 编程工具", "Connect AI coding tools"), L("这台 Mac 上没找到 Claude Code、Codex 或 Antigravity。装好其中任意一个后，再从菜单栏的 EdgeDock 图标里选「接入 AI 编程工具…」。", "Claude Code, Codex and Antigravity aren't installed on this Mac. Install any of them, then choose “Connect AI Coding Tools…” from the EdgeDock menu bar icon."))
            return
        }
        let list = tools.map { t -> String in
            let name = (t["name"] as? String) ?? ""
            return ((t["installed"] as? Bool) == true) ? "✓ \(name)" : L("– \(name)（未安装，跳过）", "– \(name) (not installed, skipped)")
        }.joined(separator: "\n")
        let ask = NSAlert()
        ask.messageText = L("把看板接入你的 AI 编程工具？", "Connect EdgeDock to your AI coding tools?")
        ask.informativeText = L("\(list)\n\n会让这些工具把进度、提问和额度报到 EdgeDock，并同步协作规则。Claude 和 Codex 要你批准的操作，也能直接在侧栏点「允许 / 拒绝」（看板没开时照常在原 App 里问你）。改动前会先备份原来的设置，已有的设置不动。", "\(list)\n\nThese tools will report progress, questions and usage to EdgeDock, and share the collaboration rules. When Claude or Codex needs your approval, you can Allow or Deny right from the rail (if EdgeDock isn't open, they ask in their own app as usual). Your current settings are backed up first and left as they are.")
        ask.addButton(withTitle: L("一键接入", "Connect"))
        ask.addButton(withTitle: L("以后再说", "Not Now"))
        let answer = ask.runModal()
        UserDefaults.standard.set(true, forKey: connectOfferedKey)
        guard answer == .alertFirstButtonReturn else { return }

        guard let done = runConnect(check: false) else {
            showAlert(L("接入失败", "Couldn't connect"), L("后台程序没能运行，请重新安装 App 后再试。", "The background helper didn't run. Please reinstall the app and try again."))
            return
        }
        if let error = done["error"] as? String {
            showAlert(L("还不能接入", "Can't connect yet"), error)
            return
        }
        var lines: [String] = []
        var failed = false
        for t in (done["tools"] as? [[String: Any]]) ?? [] where (t["installed"] as? Bool) == true {
            lines.append((t["name"] as? String) ?? "")
            for s in (t["steps"] as? [[String: Any]]) ?? [] {
                let ok = (s["ok"] as? Bool) == true
                if !ok { failed = true }
                lines.append("  \(ok ? "✓" : "✗") \((s["what"] as? String) ?? "")：\((s["detail"] as? String) ?? "")")
            }
        }
        lines.append("")
        lines.append(L("请重新打开这些 AI 工具（或新开一个会话），接入才会生效。", "Reopen these AI tools (or start a new session) for the connection to take effect."))
        showAlert(failed ? L("部分接入没成功", "Some connections failed") : L("已接入", "Connected"), lines.joined(separator: "\n"))
    }

    private func showAlert(_ title: String, _ text: String) {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = text
        alert.addButton(withTitle: L("好", "OK"))
        alert.runModal()
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if currentLayoutMode == "full" {
            showStudioWindow(activate: true)
        } else {
            showFloatingPanel(activate: true)
        }
        return true
    }

    func applicationWillTerminate(_ notification: Notification) {
        hitTestTimer?.invalidate()
        hitTestTimer = nil
        if let monitor = outsideClickMonitor { NSEvent.removeMonitor(monitor) }
        outsideClickMonitor = nil
        watchdogTimer?.cancel()
        watchdogTimer = nil
        if let proc = backendProcess, proc.isRunning {
            proc.terminate()
        }
    }

    // MARK: - Main Menu (Cmd+C/V/X/A/Z/Q in WKWebView)
    private func setupMainMenu() {
        let mainMenu = NSMenu()

        let appMenuItem = NSMenuItem()
        mainMenu.addItem(appMenuItem)
        let appMenu = NSMenu()
        appMenu.addItem(NSMenuItem(title: L("关于 EdgeDock", "About EdgeDock"), action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: ""))
        appMenu.addItem(NSMenuItem(title: L("接入 AI 编程工具…", "Connect AI Coding Tools…"), action: #selector(connectTools), keyEquivalent: ""))
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(NSMenuItem(title: L("退出 EdgeDock", "Quit EdgeDock"), action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q"))
        appMenuItem.submenu = appMenu

        let editMenuItem = NSMenuItem()
        mainMenu.addItem(editMenuItem)
        let editMenu = NSMenu(title: L("编辑", "Edit"))
        editMenu.addItem(NSMenuItem(title: L("撤销", "Undo"), action: Selector(("undo:")), keyEquivalent: "z"))
        editMenu.addItem(NSMenuItem(title: L("重做", "Redo"), action: Selector(("redo:")), keyEquivalent: "Z"))
        editMenu.addItem(NSMenuItem.separator())
        editMenu.addItem(NSMenuItem(title: L("剪切", "Cut"), action: #selector(NSText.cut(_:)), keyEquivalent: "x"))
        editMenu.addItem(NSMenuItem(title: L("拷贝", "Copy"), action: #selector(NSText.copy(_:)), keyEquivalent: "c"))
        editMenu.addItem(NSMenuItem(title: L("粘贴", "Paste"), action: #selector(NSText.paste(_:)), keyEquivalent: "v"))
        editMenu.addItem(NSMenuItem(title: L("全选", "Select All"), action: #selector(NSText.selectAll(_:)), keyEquivalent: "a"))
        editMenuItem.submenu = editMenu

        NSApp.mainMenu = mainMenu
    }

    // MARK: - Menu Bar Controller
    private func setupStatusBar() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let button = statusItem.button {
            if let img = NSImage(systemSymbolName: "sparkles", accessibilityDescription: "EdgeDock") {
                img.isTemplate = true
                button.image = img
            } else {
                button.title = "VP"
            }
            button.toolTip = "EdgeDock"
        }

        if let button = statusItem.button {
            let dot = NSView(frame: NSRect(x: button.bounds.maxX - 9, y: button.isFlipped ? 3 : button.bounds.maxY - 9, width: 6, height: 6))
            dot.autoresizingMask = [.minXMargin]
            dot.wantsLayer = true
            dot.layer?.backgroundColor = NSColor.systemOrange.cgColor
            dot.layer?.cornerRadius = 3
            button.addSubview(dot)
            updateDot = dot
        }

        let menu = NSMenu()
        let update = NSMenuItem(title: "", action: #selector(openUpdatePage), keyEquivalent: "")
        let skip = NSMenuItem(title: L("跳过这个版本", "Skip This Version"), action: #selector(skipUpdate), keyEquivalent: "")
        let line = NSMenuItem.separator()
        for item in [update, skip, line] { menu.addItem(item) }
        (updateItem, skipUpdateItem, updateSeparator) = (update, skip, line)
        menu.addItem(NSMenuItem(title: L("显示 / 隐藏窗口", "Show / Hide Window"), action: #selector(toggleVisibility), keyEquivalent: ""))
        menu.addItem(NSMenuItem.separator())
        menu.addItem(NSMenuItem(title: L("贴边悬浮窗", "Dock to Edge"), action: #selector(switchToDock), keyEquivalent: ""))
        menu.addItem(NSMenuItem(title: L("收起为极简竖条", "Collapse to Slim Bar"), action: #selector(switchToCollapsed), keyEquivalent: ""))
        menu.addItem(NSMenuItem(title: L("切换左右贴边", "Switch Side"), action: #selector(toggleDockSide), keyEquivalent: ""))
        let tuck = NSMenuItem(title: L("不用时缩进屏幕边", "Tuck Into Edge When Idle"), action: #selector(toggleAutoTuck), keyEquivalent: "")
        tuck.state = autoTuckOn ? .on : .off
        autoTuckItem = tuck
        menu.addItem(tuck)
        menu.addItem(NSMenuItem.separator())
        // The full-screen workbench is hidden for now (see SHOW_FULL_MODE in src/App.tsx).
        // menu.addItem(NSMenuItem(title: "全屏工作台 · 组织架构", action: #selector(switchToOrg), keyEquivalent: ""))
        // menu.addItem(NSMenuItem(title: "全屏工作台 · 路线图谱", action: #selector(switchToGraph), keyEquivalent: ""))
        // menu.addItem(NSMenuItem.separator())
        menu.addItem(NSMenuItem(title: L("在浏览器中打开", "Open in Browser"), action: #selector(openInBrowser), keyEquivalent: ""))
        menu.addItem(NSMenuItem(title: L("接入 AI 编程工具…", "Connect AI Coding Tools…"), action: #selector(connectTools), keyEquivalent: ""))
        menu.addItem(NSMenuItem(title: L("权限说明与申请…", "Permissions…"), action: #selector(showPermissions), keyEquivalent: ""))
        let remind = NSMenuItem(title: L("有新版本时提醒", "Remind Me of New Versions"), action: #selector(toggleUpdateReminder), keyEquivalent: "")
        menu.addItem(remind)
        updateReminderItem = remind
        menu.addItem(NSMenuItem(title: L("退出 EdgeDock", "Quit EdgeDock"), action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q"))
        statusItem.menu = menu
    }

    // MARK: - WebView & Windows
    private func setupWebView() {
        let contentController = WKUserContentController()
        contentController.add(self, name: "edgedock")

        let config = WKWebViewConfiguration()
        config.userContentController = contentController

        webView = FirstMouseWebView(frame: .zero, configuration: config)
        webView.autoresizingMask = [.width, .height]
        webView.navigationDelegate = self
        webView.setValue(false, forKey: "drawsBackground")
    }

    private func setupWindows() {
        floatingPanel = FloatingPanel(
            contentRect: NSRect(x: 0, y: 0, width: 364, height: 740),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        floatingPanel.isOpaque = false
        floatingPanel.backgroundColor = .clear
        floatingPanel.hasShadow = false
        floatingPanel.level = .floating
        // A panel hides itself when its app stops being the active one unless told otherwise,
        // which is why the bookmarks vanished behind whichever app was clicked.
        floatingPanel.hidesOnDeactivate = false
        floatingPanel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        floatingPanel.isMovableByWindowBackground = false

        // The page cannot blur the other apps behind a see-through window; this view can.
        // It is masked to exactly the boxes the page draws.
        floatingContainer = NSView(frame: NSRect(x: 0, y: 0, width: 364, height: 740))

        let studioRect = NSRect(x: 0, y: 0, width: 1280, height: 840)
        studioWindow = NSWindow(
            contentRect: studioRect,
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        studioWindow.title = "EdgeDock"
        studioWindow.titlebarAppearsTransparent = true
        studioWindow.titleVisibility = .hidden
        studioWindow.backgroundColor = NSColor(red: 0.027, green: 0.043, blue: 0.078, alpha: 1.0)
        studioWindow.minSize = NSSize(width: 960, height: 640)
        studioWindow.delegate = self
        studioWindow.isReleasedWhenClosed = false
        studioWindow.center()
    }

    private func showFloatingPanel(activate: Bool) {
        studioWindow.orderOut(nil)
        if webView.superview !== floatingContainer {
            if floatingPanel.contentView !== floatingContainer {
                floatingPanel.contentView = floatingContainer
            }
            webView.removeFromSuperview()
            webView.frame = floatingContainer.bounds
            floatingContainer.addSubview(webView)
        }
        updateFloatingFrame(animate: false)
        floatingPanel.orderFrontRegardless()
        if activate {
            floatingPanel.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    private func showStudioWindow(activate: Bool) {
        floatingPanel.orderOut(nil)
        if studioWindow.contentView !== webView {
            webView.removeFromSuperview()
            studioWindow.contentView = webView
        }
        studioWindow.makeKeyAndOrderFront(nil)
        if activate {
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    private func updateFloatingFrame(animate: Bool) {
        guard let screen = NSScreen.main ?? NSScreen.screens.first else { return }
        let visible = screen.visibleFrame

        // Roomy enough for a chat panel dragged wider or taller; clicks outside what the page
        // draws fall through to the apps behind, so the extra size costs nothing.
        let panelHeight = max(400, visible.height - 16)
        let panelWidth = min(1280, visible.width - 24)
        let x = currentDockSide == "left" ? visible.minX : (visible.maxX - panelWidth)
        let y = visible.midY - panelHeight / 2
        let targetFrame = NSRect(x: x, y: y, width: panelWidth, height: panelHeight)

        if floatingPanel.frame != targetFrame {
            floatingPanel.setFrame(targetFrame, display: true, animate: false)
            floatingPanel.invalidateShadow()
        }
        updateClickThrough()
    }

    private func startHitTestTimer() {
        hitTestTimer?.invalidate()
        let timer = Timer(timeInterval: 0.025, repeats: true) { [weak self] _ in
            self?.updateClickThrough()
        }
        RunLoop.main.add(timer, forMode: .common)
        hitTestTimer = timer
    }

    /// Clicking anywhere else puts the open bookmark back. Global monitors only see clicks that
    /// went to other apps.
    private func startOutsideClickMonitor() {
        outsideClickMonitor = NSEvent.addGlobalMonitorForEvents(
            matching: [.leftMouseDown, .leftMouseUp, .rightMouseDown]
        ) { [weak self] event in
            guard let self else { return }
            let open = self.currentLayoutMode == "dock" && self.currentDockState == "expanded" && !self.currentHasModal
            // A click just as the pointer arrives can still fall through what is drawn here.
            let outside = open && !self.isOverDrawnArea(NSEvent.mouseLocation) && Self.isAppArea(at: NSEvent.mouseLocation)
            switch event.type {
            case .leftMouseDown:
                self.pressedOutside = outside
            case .leftMouseUp:
                // On release, so a file dragged over from another app can still be dropped here.
                if self.pressedOutside && open && !self.isOverDrawnArea(NSEvent.mouseLocation) { self.reportOutsideClick() }
                self.pressedOutside = false
            default:
                if outside { self.reportOutsideClick() }
            }
        }
    }

    private func reportOutsideClick() {
        webView.evaluateJavaScript("window.__edgedockOutsideClick && window.__edgedockOutsideClick()", completionHandler: nil)
    }

    /// Whether a click here lands on an app window, the desktop or the Dock. The menu bar, menus
    /// and input-method candidates sit above those, and picking a word while typing in the chat
    /// box must not close it.
    private static func isAppArea(at point: NSPoint) -> Bool {
        let number = NSWindow.windowNumber(at: point, belowWindowWithWindowNumber: 0)
        guard number > 0,
              let info = CGWindowListCopyWindowInfo(.optionIncludingWindow, CGWindowID(number)) as? [[String: Any]],
              let layer = info.first?[kCGWindowLayer as String] as? Int
        else { return true }
        return layer <= Int(CGWindowLevelForKey(.dockWindow))
    }

    private func activeInteractiveScreenRect() -> NSRect {
        let frame = floatingPanel.frame
        if currentHasModal || currentDockState == "expanded" {
            return frame
        }
        if currentDockState == "collapsed" {
            let w: CGFloat = 76
            let h: CGFloat = min(400, frame.height)
            let x = currentDockSide == "left" ? frame.minX : (frame.maxX - w)
            let y = frame.midY - h / 2
            return NSRect(x: x, y: y, width: w, height: h)
        }
        let w: CGFloat = min(360, frame.width)
        let x = currentDockSide == "left" ? frame.minX : (frame.maxX - w)
        return NSRect(x: x, y: frame.minY, width: w, height: frame.height)
    }

    private func isOverDrawnArea(_ point: NSPoint) -> Bool {
        let frame = floatingPanel.frame
        return currentRects.contains { r in
            NSRect(x: frame.minX + r.minX, y: frame.maxY - r.maxY, width: r.width, height: r.height)
                .insetBy(dx: -6, dy: -6)
                .contains(point)
        }
    }

    private func updateClickThrough() {
        guard currentLayoutMode == "dock", floatingPanel.isVisible else {
            if floatingPanel.ignoresMouseEvents {
                floatingPanel.ignoresMouseEvents = false
            }
            return
        }
        if sideDragRail != nil {
            // The drag keeps the window listening wherever the pointer goes; letting go of
            // the button ends it even if the page never hears about it.
            if floatingPanel.ignoresMouseEvents { floatingPanel.ignoresMouseEvents = false }
            if NSEvent.pressedMouseButtons & 1 == 0 {
                finishSideDrag(commit: true)
            } else {
                updateSideDrag()
            }
            return
        }
        let mouse = NSEvent.mouseLocation
        let inside: Bool
        if currentRects.isEmpty || currentHasModal {
            inside = activeInteractiveScreenRect().contains(mouse)
        } else {
            // Only what is drawn takes clicks; the rest of the window is see-through.
            inside = isOverDrawnArea(mouse)
        }
        let shouldIgnore = !inside
        if floatingPanel.ignoresMouseEvents != shouldIgnore {
            floatingPanel.ignoresMouseEvents = shouldIgnore
            if shouldIgnore {
                // The page gets no more mouse events, so tell it the pointer has gone.
                lastReportedPointer = nil
                webView.evaluateJavaScript("window.__edgedockPointerLeft && window.__edgedockPointerLeft()", completionHandler: nil)
            }
        }
        // A window that is not key receives no mouse-move events, so hovering would do nothing
        // while the user works in another app. Report the pointer to the page ourselves.
        if inside && !floatingPanel.isKeyWindow {
            let frame = floatingPanel.frame
            // Kept inside the page: against the screen edge the pointer can sit on the window's
            // last half pixel, and rounding up would report a point just outside it.
            let point = NSPoint(
                x: min(max((mouse.x - frame.minX).rounded(.down), 0), frame.width - 1),
                y: min(max((frame.maxY - mouse.y).rounded(.down), 0), frame.height - 1)
            )
            if point != lastReportedPointer {
                lastReportedPointer = point
                webView.evaluateJavaScript(
                    "window.__edgedockPointerAt && window.__edgedockPointerAt(\(point.x), \(point.y))",
                    completionHandler: nil
                )
            }
        }
    }

    // MARK: - NSWindowDelegate
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if sender === studioWindow {
            sendDesktopCommand("dock")
            return false
        }
        return true
    }

    // MARK: - WKScriptMessageHandler
    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == "edgedock", let body = message.body as? [String: Any] else { return }
        if body["lang"] != nil { return }
        // Voice input for the chat box: start / stop / toggle, answered through __edgedockVoice.
        if let command = body["voice"] as? String {
            // Which agent is being talked to decides whose dictation service is used.
            let client = (body["client"] as? String) ?? "claude"
            switch command {
            case "start": voice.start(client: client)
            case "stop": voice.stop()
            default: voice.toggle(client: client)
            }
            return
        }
        // A short system sound for a session that needs you, finished, or broke.
        if let sound = body["sound"] as? String {
            playDockSound(sound)
            return
        }
        if let phase = body["sideDrag"] as? String {
            switch phase {
            case "start":
                let r = (body["rail"] as? [Double]) ?? []
                startSideDrag(rail: r.count >= 4 ? NSRect(x: r[0], y: r[1], width: r[2], height: r[3]) : nil)
            case "end": finishSideDrag(commit: true)
            default: finishSideDrag(commit: false)
            }
            return
        }
        let layoutMode = (body["layoutMode"] as? String) ?? "dock"
        let dockState = (body["dockState"] as? String) ?? "peek"
        let dockSide = (body["dockSide"] as? String) ?? "right"
        let hasModal = (body["hasModal"] as? Bool) ?? false

        let modeChanged = layoutMode != currentLayoutMode
        let sideChanged = dockSide != currentDockSide
        currentLayoutMode = layoutMode
        currentDockState = dockState
        currentDockSide = dockSide
        currentHasModal = hasModal
        let rawRects = ((body["rects"] as? [[Double]]) ?? []).filter { $0.count >= 4 }
        currentRects = rawRects.map { NSRect(x: $0[0], y: $0[1], width: $0[2], height: $0[3]) }
        currentRadii = rawRects.map { r in
            (CGFloat(r.count > 4 ? r[4] : 0), CGFloat(r.count > 5 ? r[5] : 0))
        }
        currentTone = (body["tone"] as? String) ?? "dark"
        updateBlurMask()

        if layoutMode == "full" {
            if modeChanged || !studioWindow.isVisible {
                showStudioWindow(activate: true)
            }
        } else {
            if modeChanged || !floatingPanel.isVisible {
                showFloatingPanel(activate: true)
            } else if sideChanged {
                updateFloatingFrame(animate: false)
            } else {
                updateClickThrough()
            }
        }
        // Again once the window has its final size, which the mask is drawn for.
        updateBlurMask()
    }

    /// One frosted view per box the page draws. Each keeps a fixed, stretchable mask for its
    /// corners and only has its frame moved, so nothing is redrawn (and nothing flashes) while
    /// a bookmark slides.
    private func updateBlurMask() {
        guard currentLayoutMode == "dock" else {
            blurViews.forEach { $0.isHidden = true }
            return
        }
        let light = currentTone == "light"
        let height = floatingContainer.bounds.height
        while blurViews.count < currentRects.count {
            let v = NSVisualEffectView(frame: .zero)
            v.blendingMode = .behindWindow
            v.state = .active
            floatingContainer.addSubview(v, positioned: .below, relativeTo: webView)
            blurViews.append(v)
            blurMaskKeys.append("")
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for (i, v) in blurViews.enumerated() {
            guard i < currentRects.count else {
                v.isHidden = true
                continue
            }
            let r = currentRects[i]
            let (rl, rr) = i < currentRadii.count ? currentRadii[i] : (0, 0)
            let left = min(rl, r.height / 2).rounded(), right = min(rr, r.height / 2).rounded()
            let maskKey = "\(left)-\(right)"
            if blurMaskKeys[i] != maskKey {
                blurMaskKeys[i] = maskKey
                v.maskImage = cornerMask(left: left, right: right)
            }
            let material: NSVisualEffectView.Material = light ? .popover : .hudWindow
            if v.material != material {
                v.material = material
                v.appearance = NSAppearance(named: light ? .aqua : .darkAqua)
            }
            let frame = NSRect(x: r.minX, y: height - r.maxY, width: r.width, height: r.height)
            if v.frame != frame { v.frame = frame }
            v.isHidden = false
        }
        CATransaction.commit()
    }

    /// A small rounded shape that stretches from its middle to any size.
    private func cornerMask(left: CGFloat, right: CGFloat) -> NSImage {
        let inset = max(left, right, 1)
        let side = inset * 2 + 1
        let image = NSImage(size: NSSize(width: side, height: side), flipped: false) { rect in
            NSColor.black.setFill()
            let path = NSBezierPath()
            path.move(to: NSPoint(x: rect.minX + left, y: rect.minY))
            path.line(to: NSPoint(x: rect.maxX - right, y: rect.minY))
            path.appendArc(withCenter: NSPoint(x: rect.maxX - right, y: rect.minY + right), radius: right, startAngle: 270, endAngle: 0)
            path.line(to: NSPoint(x: rect.maxX, y: rect.maxY - right))
            path.appendArc(withCenter: NSPoint(x: rect.maxX - right, y: rect.maxY - right), radius: right, startAngle: 0, endAngle: 90)
            path.line(to: NSPoint(x: rect.minX + left, y: rect.maxY))
            path.appendArc(withCenter: NSPoint(x: rect.minX + left, y: rect.maxY - left), radius: left, startAngle: 90, endAngle: 180)
            path.line(to: NSPoint(x: rect.minX, y: rect.minY + left))
            path.appendArc(withCenter: NSPoint(x: rect.minX + left, y: rect.minY + left), radius: left, startAngle: 180, endAngle: 270)
            path.close()
            path.fill()
            return true
        }
        image.capInsets = NSEdgeInsets(top: inset, left: inset, bottom: inset, right: inset)
        image.resizingMode = .stretch
        return image
    }

    // MARK: - WKNavigationDelegate & WKDownloadDelegate (Export MD)
    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        if navigationAction.shouldPerformDownload {
            decisionHandler(.download)
            return
        }
        // "在 Codex 打开" hands the session link to the Codex app instead of the web view.
        if let url = navigationAction.request.url, url.scheme == "codex" {
            NSWorkspace.shared.open(url)
            decisionHandler(.cancel)
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        download.delegate = self
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        download.delegate = self
    }

    func download(
        _ download: WKDownload,
        decideDestinationUsing response: URLResponse,
        suggestedFilename: String,
        completionHandler: @escaping (URL?) -> Void
    ) {
        let downloadsDir = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
            ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Downloads")
        let dest = downloadsDir.appendingPathComponent(suggestedFilename)
        try? FileManager.default.removeItem(at: dest)
        completionHandler(dest)
    }

    func downloadDidFinish(_ download: WKDownload) {
        if let downloadsDir = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first {
            let file = downloadsDir.appendingPathComponent("edgedock-roadmap.md")
            if FileManager.default.fileExists(atPath: file.path) {
                NSWorkspace.shared.activateFileViewerSelecting([file])
            }
        }
    }

    // MARK: - Menu Actions
    // MARK: - Moving the rail to the other side

    private func startSideDrag(rail: NSRect?) {
        guard currentLayoutMode == "dock", sideDragRail == nil,
              let screen = floatingPanel.screen ?? NSScreen.main else { return }
        let frame = floatingPanel.frame
        // Page points from the top-left of the web view, to screen points.
        let r = rail ?? NSRect(x: 0, y: 0, width: 72, height: 400)
        sideDragRail = NSRect(x: frame.minX + r.minX, y: frame.maxY - r.maxY, width: r.width, height: r.height)
        sideDragArmed = false
        let visible = screen.visibleFrame
        let win = sideDragWindow ?? {
            let w = NSPanel(contentRect: visible, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
            w.isOpaque = false
            w.backgroundColor = .clear
            w.hasShadow = false
            w.ignoresMouseEvents = true
            w.level = .floating
            w.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            w.hidesOnDeactivate = false
            let v = SideDragView(frame: NSRect(origin: .zero, size: visible.size))
            v.autoresizingMask = [.width, .height]
            w.contentView = v
            sideDragView = v
            sideDragWindow = w
            return w
        }()
        win.setFrame(visible, display: false)
        sideDragView?.light = currentTone == "light"
        win.order(.above, relativeTo: floatingPanel.windowNumber)
        updateSideDrag()
    }

    private func updateSideDrag() {
        guard let rail = sideDragRail, let win = sideDragWindow, let view = sideDragView else { return }
        let area = win.frame
        let mouse = NSEvent.mouseLocation
        let goingLeft = currentDockSide == "right"
        sideDragArmed = goingLeft ? mouse.x < area.midX : mouse.x > area.midX
        // In the overlay's own points.
        let y = rail.minY - area.minY
        let gx = min(max(0, mouse.x - area.minX - rail.width / 2), area.width - rail.width)
        view.ghost = NSRect(x: gx, y: y, width: rail.width, height: rail.height)
        view.slot = sideDragArmed
            ? NSRect(x: goingLeft ? 6 : area.width - rail.width - 6, y: y, width: rail.width, height: rail.height)
            : nil
        view.slotLabel = goingLeft ? L("松手移到左侧", "Release to move left") : L("松手移到右侧", "Release to move right")
        view.needsDisplay = true
    }

    private func finishSideDrag(commit: Bool) {
        guard sideDragRail != nil else { return }
        let switchSide = commit && sideDragArmed
        sideDragRail = nil
        sideDragArmed = false
        sideDragWindow?.orderOut(nil)
        webView.evaluateJavaScript("window.__edgedockSideDragEnd && window.__edgedockSideDragEnd()", completionHandler: nil)
        if switchSide { sendDesktopCommand("toggleSide") }
        updateClickThrough()
    }

    private func playDockSound(_ kind: String) {
        let name: String
        switch kind {
        case "error": name = "Basso"
        case "attention": name = "Ping"
        default: name = "Glass"
        }
        guard let sound = NSSound(named: NSSound.Name(name)) else { return }
        sound.stop()
        sound.volume = 0.6
        sound.play()
    }

    private func sendDesktopCommand(_ cmd: String) {
        webView.evaluateJavaScript("window.__edgedockDesktopCommand && window.__edgedockDesktopCommand('\(cmd)');", completionHandler: nil)
    }

    @objc private func toggleVisibility() {
        if currentLayoutMode == "full" {
            if studioWindow.isVisible { studioWindow.orderOut(nil) } else { showStudioWindow(activate: true) }
        } else {
            if floatingPanel.isVisible { floatingPanel.orderOut(nil) } else { showFloatingPanel(activate: true) }
        }
    }

    @objc private func switchToDock() {
        sendDesktopCommand("dock")
        showFloatingPanel(activate: true)
    }

    @objc private func switchToCollapsed() {
        sendDesktopCommand("collapsed")
        showFloatingPanel(activate: true)
    }

    @objc private func toggleAutoTuck() {
        let on = !autoTuckOn
        UserDefaults.standard.set(on, forKey: autoTuckKey)
        autoTuckItem?.state = on ? .on : .off
        sendDesktopCommand(on ? "autotuck:1" : "autotuck:0")
    }

    @objc private func toggleDockSide() {
        sendDesktopCommand("toggleSide")
    }

    @objc private func switchToOrg() {
        sendDesktopCommand("org")
        showStudioWindow(activate: true)
    }

    @objc private func switchToGraph() {
        sendDesktopCommand("graph")
        showStudioWindow(activate: true)
    }

    @objc private func openInBrowser() {
        if let url = URL(string: "http://127.0.0.1:\(port)/") {
            NSWorkspace.shared.open(url)
        }
    }

    // MARK: - Backend Auto-Wake
    private func probeHealth() -> Bool {
        let sem = DispatchSemaphore(value: 0)
        var ok = false
        // A downloaded app checks it is really its own board (same data folder), not some other
        // server that took over the port.
        let bundled = isBundled
        let wantDir = bundledDataDir.resolvingSymlinksInPath().path
        var req = URLRequest(url: bundled ? URL(string: "http://127.0.0.1:\(port)/api/whoami")! : healthUrl)
        req.timeoutInterval = 0.8
        URLSession.shared.dataTask(with: req) { data, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200 {
                if !bundled {
                    ok = true
                } else if let data, let v = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
                          (v["app"] as? String) == "edgedock",
                          let dir = v["dataDir"] as? String {
                    ok = URL(fileURLWithPath: dir).resolvingSymlinksInPath().path == wantDir
                }
            }
            sem.signal()
        }.resume()
        _ = sem.wait(timeout: .now() + 1.0)
        return ok
    }

    /// Checks the backend every 5s while the app is open; after two consecutive
    /// misses it relaunches the backend and reloads the web view.
    private func startBackendWatchdog() {
        watchdogTimer?.cancel()
        let timer = DispatchSource.makeTimerSource(queue: watchdogQueue)
        timer.schedule(deadline: .now() + 5, repeating: 5)
        timer.setEventHandler { [weak self] in
            guard let self else { return }
            if self.probeHealth() {
                self.watchdogMisses = 0
                return
            }
            self.watchdogMisses += 1
            guard self.watchdogMisses >= 2 else { return }
            self.watchdogMisses = 0
            self.launchBackendIfNeeded()
            if self.probeHealth() {
                DispatchQueue.main.async {
                    self.webView.load(URLRequest(url: self.baseUrl))
                }
            }
        }
        timer.resume()
        watchdogTimer = timer
    }

    private func ensureBackendRunning(completion: @escaping () -> Void) {
        watchdogQueue.async { [weak self] in
            guard let self else { return }
            self.launchBackendIfNeeded()
            completion()
        }
    }

    /// Runs on `watchdogQueue` so startup and recovery never launch two servers at once.
    private func launchBackendIfNeeded() {
        do {
            if self.isBundled {
                // Only a board this app started earlier counts; without its note of the port,
                // whatever answers on the default port belongs to something else.
                if let p = self.readPortFile() {
                    self.port = p
                    if self.probeHealth() { return }
                }
            } else if self.probeHealth() {
                return
            }
            if let old = self.backendProcess, old.isRunning {
                old.terminate()
                old.waitUntilExit()
            }
            self.backendProcess = nil

            let info = Bundle.main.infoDictionary ?? [:]
            let projectDir = (info["EdgeDockProjectDir"] as? String)
                ?? (self.isBundled ? self.bundledDataDir.path
                    : Bundle.main.bundleURL.deletingLastPathComponent().deletingLastPathComponent().path)
            if self.isBundled {
                try? FileManager.default.createDirectory(at: self.bundledDataDir, withIntermediateDirectories: true)
                try? FileManager.default.removeItem(at: self.bundledDataDir.appendingPathComponent("edgedock.port"))
            }
            let candidates = [
                Bundle.main.url(forAuxiliaryExecutable: "edgedock")?.path,
                info["EdgeDockBackendBin"] as? String,
                URL(fileURLWithPath: projectDir).appendingPathComponent("backend/target/release/edgedock").path,
            ].compactMap { $0 }

            if let backendBin = candidates.first(where: { FileManager.default.isExecutableFile(atPath: $0) }) {
                let proc = Process()
                proc.executableURL = URL(fileURLWithPath: backendBin)
                proc.arguments = ["serve"]
                proc.currentDirectoryURL = URL(fileURLWithPath: projectDir)
                var env = ProcessInfo.processInfo.environment
                env["EDGEDOCK_ROOT"] = projectDir
                env["EDGEDOCK_PARENT_PIPE"] = "1"
                env["EDGEDOCK_LANG"] = appLangIsEnglish() ? "en" : "zh"
                var dataDir = URL(fileURLWithPath: projectDir).appendingPathComponent("data")
                if self.isBundled {
                    // The backend picks the port (the default one when it is free).
                    env["EDGEDOCK_DATA_DIR"] = self.bundledDataDir.path
                    env.removeValue(forKey: "PORT")
                    dataDir = self.bundledDataDir
                } else {
                    env["PORT"] = String(self.port)
                }
                if let dataFile = info["EdgeDockDataFile"] as? String {
                    env["EDGEDOCK_DATA_FILE"] = dataFile
                    env["EDGEDOCK_TELEMETRY_ENABLED"] = "1"
                    dataDir = URL(fileURLWithPath: dataFile).deletingLastPathComponent()
                }
                if let dist = Bundle.main.url(forResource: "dist", withExtension: nil) {
                    env["EDGEDOCK_DIST_DIR"] = dist.path
                }
                proc.environment = env
                let lifeline = Pipe()
                proc.standardInput = lifeline

                try? FileManager.default.createDirectory(at: dataDir, withIntermediateDirectories: true)
                let logPath = dataDir.appendingPathComponent("edgedock.log").path
                if !FileManager.default.fileExists(atPath: logPath) {
                    FileManager.default.createFile(atPath: logPath, contents: nil)
                }
                if let fh = FileHandle(forWritingAtPath: logPath) {
                    fh.seekToEndOfFile()
                    proc.standardOutput = fh
                    proc.standardError = fh
                }

                do {
                    try proc.run()
                    self.backendProcess = proc
                    self.backendLifeline = lifeline
                } catch {
                    return
                }

                for _ in 0..<25 {
                    Thread.sleep(forTimeInterval: 0.2)
                    if self.isBundled {
                        guard let p = self.readPortFile() else { continue }
                        self.port = p
                    }
                    if self.probeHealth() { break }
                }
            }
        }
    }
}

/// Chinese or English: what the board's page last picked, else the system's language.
func L(_ zh: String, _ en: String) -> String {
    return appLangIsEnglish() ? en : zh
}

/// Always the system language, like the page.
func appLangIsEnglish() -> Bool {
    return !(Locale.preferredLanguages.first ?? "en").lowercased().hasPrefix("zh")
}

@main
enum EdgeDockMain {
    static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.run()
    }
}
