import Foundation

/// Looks at the project's public release page for a newer version, at most once a day, and
/// remembers what it found. It only reads the latest version number: nothing about the user or
/// this Mac is sent, and nothing is downloaded or installed.
final class UpdateChecker {
    enum Outcome: Equatable {
        case newer(String)
        case upToDate
        case failed
    }

    static let latestRelease = URL(string: "https://api.github.com/repos/z5396120-maker/edgedock/releases/latest")!
    static let interval: TimeInterval = 24 * 60 * 60

    private let current: String
    private let store: UserDefaults
    private let fetch: (@escaping (Data?) -> Void) -> Void
    private let now: () -> Date
    private var busy = false

    private let enabledKey = "edgedockUpdateReminder"
    private let checkedKey = "edgedockUpdateCheckedAt"
    private let latestKey = "edgedockUpdateLatest"
    private let skippedKey = "edgedockUpdateSkipped"

    init(
        current: String,
        store: UserDefaults = .standard,
        now: @escaping () -> Date = Date.init,
        fetch: @escaping (@escaping (Data?) -> Void) -> Void = UpdateChecker.askGitHub
    ) {
        self.current = current
        self.store = store
        self.now = now
        self.fetch = fetch
    }

    /// On unless turned off in the menu.
    var enabled: Bool {
        get { store.object(forKey: enabledKey) as? Bool ?? true }
        set { store.set(newValue, forKey: enabledKey) }
    }

    /// The newer version to point out, if there is one the user has not skipped.
    var pending: String? {
        guard enabled, let latest = store.string(forKey: latestKey),
              latest != store.string(forKey: skippedKey), Self.isNewer(latest, than: current) else { return nil }
        return latest
    }

    func skip(_ version: String) { store.set(version, forKey: skippedKey) }

    static func page(for version: String) -> URL {
        URL(string: "https://github.com/z5396120-maker/edgedock/releases/tag/v\(version)")!
    }

    /// The daily look. Without a connection nothing is recorded, so the next try is not a day away.
    func checkIfDue(_ done: @escaping () -> Void) {
        guard enabled else { return }
        if let last = store.object(forKey: checkedKey) as? Date {
            let age = now().timeIntervalSince(last)
            // A clock that was set back must not stop the checks for good.
            if age >= 0 && age < Self.interval { return }
        }
        check { _ in done() }
    }

    /// Looks right away. `done` runs on the main queue.
    func check(_ done: @escaping (Outcome) -> Void) {
        guard !busy else { return }
        busy = true
        fetch { data in
            DispatchQueue.main.async {
                self.busy = false
                guard let data else { return done(.failed) }
                self.store.set(self.now(), forKey: self.checkedKey)
                guard let latest = Self.version(in: data) else { return done(.failed) }
                self.store.set(latest, forKey: self.latestKey)
                done(Self.isNewer(latest, than: self.current) ? .newer(latest) : .upToDate)
            }
        }
    }

    /// `2.3.0` from a release's `tag_name` (`v2.3.0`). Anything but plain numbers is ignored: it
    /// goes into the menu and into a link.
    static func version(in data: Data) -> String? {
        guard let release = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              var tag = release["tag_name"] as? String else { return nil }
        if tag.hasPrefix("v") { tag.removeFirst() }
        return tag.range(of: #"^[0-9]{1,4}(\.[0-9]{1,4}){1,3}$"#, options: .regularExpression) == nil ? nil : tag
    }

    static func isNewer(_ a: String, than b: String) -> Bool {
        let x = a.split(separator: ".").map { Int($0) ?? 0 }
        let y = b.split(separator: ".").map { Int($0) ?? 0 }
        for i in 0..<max(x.count, y.count) {
            let (p, q) = (i < x.count ? x[i] : 0, i < y.count ? y[i] : 0)
            if p != q { return p > q }
        }
        return false
    }

    /// Answers nil when GitHub could not be reached.
    static func askGitHub(_ done: @escaping (Data?) -> Void) {
        var request = URLRequest(url: latestRelease, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 15)
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("EdgeDock", forHTTPHeaderField: "User-Agent")
        let session = URLSession(configuration: .ephemeral)
        session.dataTask(with: request) { data, response, _ in
            done(response == nil ? nil : data ?? Data())
        }.resume()
        session.finishTasksAndInvalidate()
    }
}
