import Cocoa
import WebKit

/// Takes the click that also brings the window forward, so a bookmark opens on the first
/// click even while another app is in front.
final class FirstMouseWebView: WKWebView {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

/// One bookmark or window as the shell draws it: the blur of whatever is behind, a tinted
/// sheet and a hairline ring. The page only draws the words on top.
final class GlassBox: NSView {
    private let blur = NSVisualEffectView()
    private let sheet = NSView()
    private var pulseKey = ""
    var leaving = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.masksToBounds = true
        blur.frame = bounds
        blur.blendingMode = .behindWindow
        blur.state = .active
        blur.wantsLayer = true
        blur.layer?.masksToBounds = true
        addSubview(blur)
        sheet.frame = bounds
        sheet.wantsLayer = true
        sheet.layer?.borderWidth = 1
        addSubview(sheet)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    // Sized by hand: springs-and-struts cannot grow a view that started with no size, which
    // left some boxes without their blur or with it in the wrong place.
    override func resizeSubviews(withOldSize oldSize: NSSize) {
        blur.frame = bounds
        sheet.frame = bounds
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func style(left: CGFloat, right: CGFloat, fill: NSColor, ring: NSColor, light: Bool, pulse: Bool) {
        var corners: CACornerMask = []
        if left > 0 { corners.formUnion([.layerMinXMinYCorner, .layerMinXMaxYCorner]) }
        if right > 0 { corners.formUnion([.layerMaxXMinYCorner, .layerMaxXMaxYCorner]) }
        let radius = max(left, right)
        for l in [layer, blur.layer, sheet.layer] {
            l?.cornerRadius = radius
            l?.maskedCorners = corners
        }
        let material: NSVisualEffectView.Material = light ? .popover : .hudWindow
        if blur.material != material {
            blur.material = material
            blur.appearance = NSAppearance(named: light ? .aqua : .darkAqua)
        }
        sheet.layer?.backgroundColor = fill.cgColor
        sheet.layer?.borderColor = ring.cgColor
        sheet.layer?.borderWidth = pulse ? 1.5 : 1

        // "Needs you": the ring breathes.
        let key = pulse ? "\(ring)" : ""
        if key != pulseKey {
            pulseKey = key
            sheet.layer?.removeAnimation(forKey: "pulse")
            if pulse {
                let a = CABasicAnimation(keyPath: "borderColor")
                a.fromValue = ring.withAlphaComponent(0.45).cgColor
                a.toValue = ring.withAlphaComponent(1).cgColor
                a.duration = 0.8
                a.autoreverses = true
                a.repeatCount = .infinity
                a.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                sheet.layer?.add(a, forKey: "pulse")
            }
        }
    }
}

struct BoxSpec {
    var id: String
    var rect: NSRect
    var left: CGFloat
    var right: CGFloat
    var fill: NSColor
    var ring: NSColor
    var pulse: Bool
}

/// "rgba(34, 38, 50, 0.42)" as the page's stylesheet gives it.
func parseCSSColor(_ text: String) -> NSColor {
    let parts = text.split(whereSeparator: { !"0123456789.".contains($0) }).compactMap { Double($0) }
    guard parts.count >= 3 else { return .clear }
    return NSColor(
        srgbRed: CGFloat(parts[0] / 255), green: CGFloat(parts[1] / 255), blue: CGFloat(parts[2] / 255),
        alpha: CGFloat(parts.count > 3 ? parts[3] : 1)
    )
}

final class FloatingPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, WKScriptMessageHandler, WKNavigationDelegate, WKDownloadDelegate {
    private let baseUrl = URL(string: "http://127.0.0.1:3456/?desktop=1")!
    private let healthUrl = URL(string: "http://127.0.0.1:3456/api/state")!

    private var webView: WKWebView!
    private var floatingPanel: FloatingPanel!
    private var studioWindow: NSWindow!
    private var statusItem: NSStatusItem!
    private var backendProcess: Process?
    private var hitTestTimer: Timer?
    private var watchdogTimer: DispatchSourceTimer?
    private let watchdogQueue = DispatchQueue(label: "com.vibeplan.studio.watchdog")
    private var watchdogMisses = 0

    private var currentLayoutMode = "dock"
    private var currentDockState = "peek"
    private var currentDockSide = "right"
    private var currentHasModal = false
    /// Boxes the page is really drawing, in web-view points from its top-left corner.
    private var currentRects: [NSRect] = []
    /// Left and right corner radius of each box, for the frosted backing behind it.
    private var currentBoxes: [BoxSpec] = []
    private var currentTone = "dark"
    private var glassBoxes: [String: GlassBox] = [:]
    private var lastBoxKey = ""
    /// Holds the frosted backing with the web view on top of it.
    private var floatingContainer: NSView!
    private var lastReportedPointer: NSPoint?

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        setupMainMenu()
        setupStatusBar()
        setupWebView()
        setupWindows()
        startHitTestTimer()

        ensureBackendRunning { [weak self] in
            DispatchQueue.main.async {
                guard let self else { return }
                self.webView.load(URLRequest(url: self.baseUrl))
                self.showFloatingPanel(activate: true)
                self.startBackendWatchdog()
            }
        }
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
        appMenu.addItem(NSMenuItem(title: "关于 VibePlan Studio", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: ""))
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(NSMenuItem(title: "退出 VibePlan Studio", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q"))
        appMenuItem.submenu = appMenu

        let editMenuItem = NSMenuItem()
        mainMenu.addItem(editMenuItem)
        let editMenu = NSMenu(title: "编辑")
        editMenu.addItem(NSMenuItem(title: "撤销", action: Selector(("undo:")), keyEquivalent: "z"))
        editMenu.addItem(NSMenuItem(title: "重做", action: Selector(("redo:")), keyEquivalent: "Z"))
        editMenu.addItem(NSMenuItem.separator())
        editMenu.addItem(NSMenuItem(title: "剪切", action: #selector(NSText.cut(_:)), keyEquivalent: "x"))
        editMenu.addItem(NSMenuItem(title: "拷贝", action: #selector(NSText.copy(_:)), keyEquivalent: "c"))
        editMenu.addItem(NSMenuItem(title: "粘贴", action: #selector(NSText.paste(_:)), keyEquivalent: "v"))
        editMenu.addItem(NSMenuItem(title: "全选", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a"))
        editMenuItem.submenu = editMenu

        NSApp.mainMenu = mainMenu
    }

    // MARK: - Menu Bar Controller
    private func setupStatusBar() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let button = statusItem.button {
            if let img = NSImage(systemSymbolName: "sparkles", accessibilityDescription: "VibePlan Studio") {
                img.isTemplate = true
                button.image = img
            } else {
                button.title = "VP"
            }
            button.toolTip = "VibePlan Studio"
        }

        let menu = NSMenu()
        menu.addItem(NSMenuItem(title: "显示 / 隐藏窗口", action: #selector(toggleVisibility), keyEquivalent: ""))
        menu.addItem(NSMenuItem.separator())
        menu.addItem(NSMenuItem(title: "贴边悬浮窗", action: #selector(switchToDock), keyEquivalent: ""))
        menu.addItem(NSMenuItem(title: "收起为极简竖条", action: #selector(switchToCollapsed), keyEquivalent: ""))
        menu.addItem(NSMenuItem(title: "切换左右贴边", action: #selector(toggleDockSide), keyEquivalent: ""))
        menu.addItem(NSMenuItem.separator())
        menu.addItem(NSMenuItem(title: "全屏工作台 · 组织架构", action: #selector(switchToOrg), keyEquivalent: ""))
        menu.addItem(NSMenuItem(title: "全屏工作台 · 路线图谱", action: #selector(switchToGraph), keyEquivalent: ""))
        menu.addItem(NSMenuItem.separator())
        menu.addItem(NSMenuItem(title: "在浏览器中打开", action: #selector(openInBrowser), keyEquivalent: ""))
        menu.addItem(NSMenuItem(title: "退出 VibePlan Studio", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q"))
        statusItem.menu = menu
    }

    // MARK: - WebView & Windows
    private func setupWebView() {
        let contentController = WKUserContentController()
        contentController.add(self, name: "vibeplan")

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
        studioWindow.title = "VibePlan Studio"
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

        let panelHeight = min(800, visible.height - 32)
        let panelWidth = min(848, visible.width - 24)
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

    private func updateClickThrough() {
        guard currentLayoutMode == "dock", floatingPanel.isVisible else {
            if floatingPanel.ignoresMouseEvents {
                floatingPanel.ignoresMouseEvents = false
            }
            return
        }
        let mouse = NSEvent.mouseLocation
        let inside: Bool
        if currentRects.isEmpty || currentHasModal {
            inside = activeInteractiveScreenRect().contains(mouse)
        } else {
            // Only what is drawn takes clicks; the rest of the window is see-through.
            let frame = floatingPanel.frame
            inside = currentRects.contains { r in
                NSRect(x: frame.minX + r.minX, y: frame.maxY - r.maxY, width: r.width, height: r.height)
                    .insetBy(dx: -6, dy: -6)
                    .contains(mouse)
            }
        }
        let shouldIgnore = !inside
        if floatingPanel.ignoresMouseEvents != shouldIgnore {
            floatingPanel.ignoresMouseEvents = shouldIgnore
            if shouldIgnore {
                // The page gets no more mouse events, so tell it the pointer has gone.
                lastReportedPointer = nil
                webView.evaluateJavaScript("window.__vibeplanPointerLeft && window.__vibeplanPointerLeft()", completionHandler: nil)
            }
        }
        // A window that is not key receives no mouse-move events, so hovering would do nothing
        // while the user works in another app. Report the pointer to the page ourselves.
        if inside && !floatingPanel.isKeyWindow {
            let frame = floatingPanel.frame
            let point = NSPoint(x: (mouse.x - frame.minX).rounded(), y: (frame.maxY - mouse.y).rounded())
            if point != lastReportedPointer {
                lastReportedPointer = point
                webView.evaluateJavaScript(
                    "window.__vibeplanPointerAt && window.__vibeplanPointerAt(\(point.x), \(point.y))",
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
        guard message.name == "vibeplan", let body = message.body as? [String: Any] else { return }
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
        // What to draw: where each box will end up (not where it is mid-animation), its
        // corners and its colours. The same boxes are the only places that take clicks.
        currentBoxes = ((body["boxes"] as? [[String: Any]]) ?? []).compactMap { b in
            guard let x = b["x"] as? Double, let y = b["y"] as? Double,
                  let w = b["w"] as? Double, let h = b["h"] as? Double, w > 0, h > 0 else { return nil }
            return BoxSpec(
                id: (b["id"] as? String) ?? "",
                rect: NSRect(x: x, y: y, width: w, height: h),
                left: CGFloat((b["rl"] as? Double) ?? 0),
                right: CGFloat((b["rr"] as? Double) ?? 0),
                fill: parseCSSColor((b["fill"] as? String) ?? ""),
                ring: parseCSSColor((b["ring"] as? String) ?? ""),
                pulse: (b["pulse"] as? Bool) ?? false
            )
        }
        currentRects = currentBoxes.map { $0.rect }
        currentTone = (body["tone"] as? String) ?? "dark"
        updateGlassBoxes()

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
        // Again once the window has its final size.
        updateGlassBoxes()
    }

    /// Moves each glass box to where the page says its bookmark or window will be, with the
    /// same timing the page uses for the words inside it.
    private func updateGlassBoxes() {
        guard currentLayoutMode == "dock" else {
            glassBoxes.values.forEach { $0.isHidden = true }
            lastBoxKey = ""
            return
        }
        let height = floatingContainer.bounds.height
        let key = "\(currentTone)|\(height)|\(currentBoxes.map { "\($0.id)\($0.rect)\($0.left)\($0.right)\($0.fill)\($0.ring)\($0.pulse)" })"
        if key == lastBoxKey { return }
        lastBoxKey = key

        let light = currentTone == "light"
        var wanted = Set<String>()
        for spec in currentBoxes {
            wanted.insert(spec.id)
            let box: GlassBox
            if let existing = glassBoxes[spec.id] {
                box = existing
            } else {
                box = GlassBox(frame: .zero)
                box.isHidden = true
                floatingContainer.addSubview(box, positioned: .below, relativeTo: webView)
                glassBoxes[spec.id] = box
            }
            let frame = NSRect(x: spec.rect.minX, y: height - spec.rect.maxY, width: spec.rect.width, height: spec.rect.height)
            if box.isHidden || box.leaving {
                // Just appeared: in place at once, faded in.
                box.leaving = false
                CATransaction.begin()
                CATransaction.setDisableActions(true)
                box.layer?.removeAllAnimations()
                box.frame = frame
                box.resizeSubviews(withOldSize: .zero)
                box.style(left: spec.left, right: spec.right, fill: spec.fill, ring: spec.ring, light: light, pulse: spec.pulse)
                box.alphaValue = 0
                box.isHidden = false
                CATransaction.commit()
                NSAnimationContext.runAnimationGroup { ctx in
                    ctx.duration = 0.2
                    box.animator().alphaValue = 1
                }
            } else {
                if box.frame != frame {
                    // Turned round mid-move: carry on from where it is on screen, not from
                    // where it was last told to go.
                    if let shown = box.layer?.presentation()?.frame, shown != box.frame {
                        CATransaction.begin()
                        CATransaction.setDisableActions(true)
                        box.layer?.removeAllAnimations()
                        box.frame = shown
                        box.resizeSubviews(withOldSize: .zero)
                        CATransaction.commit()
                    }
                    NSAnimationContext.runAnimationGroup { ctx in
                        ctx.duration = 0.34
                        ctx.timingFunction = CAMediaTimingFunction(controlPoints: 0.22, 1, 0.36, 1)
                        ctx.allowsImplicitAnimation = true
                        box.animator().frame = frame
                        box.resizeSubviews(withOldSize: .zero)
                    }
                }
                box.style(left: spec.left, right: spec.right, fill: spec.fill, ring: spec.ring, light: light, pulse: spec.pulse)
            }
        }
        // Gone from the page: fade out where it stands instead of being reused elsewhere.
        for (id, box) in glassBoxes where !wanted.contains(id) && !box.isHidden && !box.leaving {
            box.leaving = true
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.14
                box.animator().alphaValue = 0
            }, completionHandler: { [weak box] in
                guard let box = box, box.leaving else { return }
                box.leaving = false
                box.isHidden = true
            })
        }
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
            let file = downloadsDir.appendingPathComponent("vibeplan-roadmap.md")
            if FileManager.default.fileExists(atPath: file.path) {
                NSWorkspace.shared.activateFileViewerSelecting([file])
            }
        }
    }

    // MARK: - Menu Actions
    private func sendDesktopCommand(_ cmd: String) {
        webView.evaluateJavaScript("window.__vibeplanDesktopCommand && window.__vibeplanDesktopCommand('\(cmd)');", completionHandler: nil)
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
        if let url = URL(string: "http://127.0.0.1:3456/") {
            NSWorkspace.shared.open(url)
        }
    }

    // MARK: - Backend Auto-Wake
    private func probeHealth() -> Bool {
        let sem = DispatchSemaphore(value: 0)
        var ok = false
        var req = URLRequest(url: healthUrl)
        req.timeoutInterval = 0.8
        URLSession.shared.dataTask(with: req) { _, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200 {
                ok = true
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
            if self.probeHealth() {
                return
            }
            if let old = self.backendProcess, old.isRunning {
                old.terminate()
                old.waitUntilExit()
            }
            self.backendProcess = nil

            let info = Bundle.main.infoDictionary ?? [:]
            let projectDir = (info["VibePlanProjectDir"] as? String)
                ?? Bundle.main.bundleURL.deletingLastPathComponent().deletingLastPathComponent().path
            let candidates = [
                info["VibePlanBackendBin"] as? String,
                URL(fileURLWithPath: projectDir).appendingPathComponent("backend/target/release/vibeplan").path,
            ].compactMap { $0 }

            if let backendBin = candidates.first(where: { FileManager.default.isExecutableFile(atPath: $0) }) {
                let proc = Process()
                proc.executableURL = URL(fileURLWithPath: backendBin)
                proc.arguments = ["serve"]
                proc.currentDirectoryURL = URL(fileURLWithPath: projectDir)
                var env = ProcessInfo.processInfo.environment
                env["VIBEPLAN_ROOT"] = projectDir
                proc.environment = env

                let dataDir = URL(fileURLWithPath: projectDir).appendingPathComponent("data")
                try? FileManager.default.createDirectory(at: dataDir, withIntermediateDirectories: true)
                let logPath = dataDir.appendingPathComponent("vibeplan-studio.log").path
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
                } catch {
                    return
                }

                for _ in 0..<25 {
                    Thread.sleep(forTimeInterval: 0.2)
                    if self.probeHealth() { break }
                }
            }
        }
    }
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
