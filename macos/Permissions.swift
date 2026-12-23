import AVFoundation
import Cocoa
import Security
import Speech

/// Everything macOS will ask about, explained in one window and then asked for in one go, so no
/// prompt turns up later while nobody is looking (an unanswered one leaves a woken agent hanging).
///
/// The app has no paid Apple signature, so macOS treats every new build as a different app and
/// forgets the answers. That is why this is offered once per build, not once ever.
final class PermissionGuide {
    enum Answer { case allowed, denied }

    struct Item {
        let symbol: String
        let title: String
        let reason: String
        /// Asks macOS, which shows its prompt if it has no answer yet. `done` may run on any queue.
        let ask: (@escaping (Answer) -> Void) -> Void
    }

    private static let offeredKey = "edgedockPermissionsOfferedBuild"
    private var asking = false

    static let items: [Item] = [
        folder(.documentDirectory, "doc", L("「文稿」文件夹", "Documents folder")),
        folder(.desktopDirectory, "menubar.dock.rectangle", L("「桌面」文件夹", "Desktop folder")),
        folder(.downloadsDirectory, "arrow.down.circle", L("「下载」文件夹", "Downloads folder")),
        Item(
            symbol: "mic",
            title: L("麦克风", "Microphone"),
            reason: L("在对话框里用语音输入。只在你点了麦克风按钮后才听。", "For dictating into the chat box. It listens only after you click the microphone button."),
            ask: { done in AVCaptureDevice.requestAccess(for: .audio) { done($0 ? .allowed : .denied) } }
        ),
        Item(
            symbol: "waveform",
            title: L("语音识别", "Speech recognition"),
            reason: L("其他语音服务用不了时，改用苹果的识别把话转成文字。", "Turns speech into text with Apple's recognition when the other voice services aren't available."),
            ask: { done in SFSpeechRecognizer.requestAuthorization { done($0 == .authorized ? .allowed : .denied) } }
        ),
    ]

    private static func folder(_ place: FileManager.SearchPathDirectory, _ symbol: String, _ title: String) -> Item {
        Item(
            symbol: symbol,
            title: title,
            reason: L("项目放在这里时，EdgeDock 才能在项目里叫起 Claude、Codex 和 Antigravity。", "If a project is in here, EdgeDock needs this to start Claude, Codex or Antigravity in it."),
            ask: { done in
                // Listing the folder is what makes macOS ask; it returns once the user has answered.
                DispatchQueue.global(qos: .userInitiated).async {
                    guard let url = FileManager.default.urls(for: place, in: .userDomainMask).first else { return done(.allowed) }
                    do {
                        _ = try FileManager.default.contentsOfDirectory(atPath: url.path)
                        done(.allowed)
                    } catch let error as CocoaError where error.code == .fileReadNoPermission {
                        done(.denied)
                    } catch {
                        done(.allowed)
                    }
                }
            }
        )
    }

    /// Tells one build from the next; macOS keeps its answers per this same value.
    private static func buildID() -> String? {
        var code: SecStaticCode?
        guard SecStaticCodeCreateWithPath(Bundle.main.bundleURL as CFURL, [], &code) == errSecSuccess, let code else { return nil }
        var info: CFDictionary?
        guard SecCodeCopySigningInformation(code, [], &info) == errSecSuccess else { return nil }
        return ((info as? [String: Any])?[kSecCodeInfoUnique as String] as? Data)?.map { String(format: "%02x", $0) }.joined()
    }

    /// First start of this build: explain and ask. `then` always runs, at once if there is nothing to do.
    func offerIfNew(then: @escaping () -> Void) {
        guard let build = Self.buildID(), UserDefaults.standard.string(forKey: Self.offeredKey) != build else { return then() }
        let updated = UserDefaults.standard.string(forKey: Self.offeredKey) != nil || UserDefaults.standard.bool(forKey: "edgedockConnectOffered")
        show(updated: updated) {
            UserDefaults.standard.set(build, forKey: Self.offeredKey)
            then()
        }
    }

    func show(updated: Bool = false, then: @escaping () -> Void = {}) {
        guard !asking else { return then() }
        NSApp.activate(ignoringOtherApps: true)
        guard Self.makeAlert(updated: updated).runModal() == .alertFirstButtonReturn else { return then() }
        asking = true
        askNext(Self.items[...], denied: []) { denied in
            self.asking = false
            if !denied.isEmpty { self.showDenied(denied) }
            then()
        }
    }

    static func makeAlert(updated: Bool) -> NSAlert {
        let alert = NSAlert()
        alert.messageText = updated
            ? L("更新后，macOS 要重新确认这些权限", "After an update, macOS needs these permissions again")
            : L("EdgeDock 需要这些权限", "EdgeDock needs these permissions")
        alert.informativeText = L(
            "点「一次申请完」后，macOS 会逐个弹窗，请依次点「允许」。已经允许过的不会再弹。用不到的可以不允许，其他功能照常。",
            "Click Ask for All and macOS shows one prompt after another; choose Allow in each. Anything already allowed is skipped. You can refuse what you don't need; the rest keeps working."
        )
        alert.accessoryView = list()
        alert.addButton(withTitle: L("一次申请完", "Ask for All"))
        alert.addButton(withTitle: L("以后再说", "Not Now"))
        return alert
    }

    private static func list() -> NSView {
        let width: CGFloat = 400
        let rows = items.map { item -> NSView in
            let icon = NSImageView(image: NSImage(systemSymbolName: item.symbol, accessibilityDescription: nil) ?? NSImage())
            icon.symbolConfiguration = .init(pointSize: 16, weight: .regular)
            icon.contentTintColor = .controlAccentColor
            icon.widthAnchor.constraint(equalToConstant: 24).isActive = true
            let title = NSTextField(labelWithString: item.title)
            title.font = .systemFont(ofSize: 13, weight: .semibold)
            let reason = NSTextField(wrappingLabelWithString: item.reason)
            reason.font = .systemFont(ofSize: 11)
            reason.textColor = .secondaryLabelColor
            reason.preferredMaxLayoutWidth = width - 34
            let text = NSStackView(views: [title, reason])
            text.orientation = .vertical
            text.alignment = .leading
            text.spacing = 1
            let row = NSStackView(views: [icon, text])
            row.alignment = .top
            row.spacing = 10
            return row
        }
        let stack = NSStackView(views: rows)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 10
        stack.widthAnchor.constraint(equalToConstant: width).isActive = true
        stack.frame = NSRect(origin: .zero, size: stack.fittingSize)
        return stack
    }

    /// One at a time: macOS would otherwise stack its prompts on top of each other.
    private func askNext(_ rest: ArraySlice<Item>, denied: [Item], done: @escaping ([Item]) -> Void) {
        guard let item = rest.first else { return done(denied) }
        item.ask { answer in
            DispatchQueue.main.async {
                self.askNext(rest.dropFirst(), denied: answer == .denied ? denied + [item] : denied, done: done)
            }
        }
    }

    private func showDenied(_ items: [Item]) {
        let alert = NSAlert()
        alert.messageText = L("这几项没有允许", "These were not allowed")
        alert.informativeText = items.map { "· \($0.title)" }.joined(separator: "\n") + "\n\n"
            + L("用到时再打开也行：系统设置 › 隐私与安全性，找到 EdgeDock。", "You can turn them on later in System Settings › Privacy & Security, under EdgeDock.")
        alert.addButton(withTitle: L("好", "OK"))
        alert.addButton(withTitle: L("打开系统设置", "Open System Settings"))
        if alert.runModal() == .alertSecondButtonReturn,
           let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy") {
            NSWorkspace.shared.open(url)
        }
    }
}
