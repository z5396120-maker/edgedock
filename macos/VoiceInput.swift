import AVFoundation
import Foundation
import Speech

/// Voice input for the chat box. Speech goes to the dictation service of the agent you are
/// talking to, signed in with that app's own login on this Mac:
///   Claude      → Claude Code's `/voice` service (Claude Code login in the keychain)
///   Codex       → the Codex app's dictation stream (Codex login in ~/.codex/auth.json)
///   Antigravity → the running Antigravity app's own transcription (its local service)
/// If that one cannot be reached, Apple's speech recognition takes over. Text is reported as
/// it is recognised: every event carries the whole text so far.
final class VoiceInput: NSObject, URLSessionDataDelegate {
    enum Provider: String { case claude, codex, antigravity, apple }

    /// (state, text, provider, message): state is listening / text / stopping / stopped / error.
    var onEvent: ((String, String, String, String) -> Void)?

    private let engine = AVAudioEngine()
    private var converter: AVAudioConverter?
    private let pcmFormat = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16000, channels: 1, interleaved: true)!
    private var provider: Provider = .apple
    private var running = false
    private var stopping = false
    /// Bumped on every start and fallback; late answers from an older connection are dropped.
    private var generation = 0
    private var heard = false
    private var linkOpen = false
    private var pendingAudio: [Data] = []

    // Claude / Codex (web socket)
    private var socket: URLSessionWebSocketTask?
    private var keepAlive: Timer?

    // Codex: text per utterance, in order.
    private var segments: [(id: String, text: String)] = []

    // Antigravity (its local service)
    private var agy: (port: Int, token: String)?
    private var agyStream: URLSession?
    private var agySession = ""
    private var agyBuffer = Data()
    private var agyChunk = Data()
    private var agySeq = 0
    private var agyDone = ""
    private var agyLive = ""

    // Apple
    private var recognizer: SFSpeechRecognizer?
    private var appleRequest: SFSpeechAudioBufferRecognitionRequest?
    private var appleTask: SFSpeechRecognitionTask?

    private var transcript = ""

    private static let names: [Provider: String] = [.claude: "Claude", .codex: "Codex", .antigravity: "Antigravity"]

    func toggle(client: String) { running && !stopping ? stop() : start(client: client) }

    /// `client` is the agent being talked to: claude, codex or agy / antigravity.
    func start(client: String) {
        // Still wrapping up the last one: drop its tail and start fresh.
        if running && stopping { teardown() }
        guard !running else { return }
        AVCaptureDevice.requestAccess(for: .audio) { granted in
            DispatchQueue.main.async {
                guard granted else {
                    self.emit("error", message: L("没有麦克风权限：请在 系统设置 › 隐私与安全性 › 麦克风 里允许 EdgeDock", "No microphone access. Allow EdgeDock in System Settings › Privacy & Security › Microphone."))
                    return
                }
                self.begin(client: client)
            }
        }
    }

    func stop() {
        guard running, !stopping else { return }
        stopping = true
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        // The button goes quiet at once; the final wording follows as soon as it is in.
        emit("stopping", text: transcript)
        let gen = generation
        let later = { (s: Double) in DispatchQueue.main.asyncAfter(deadline: .now() + s) { if self.generation == gen { self.finish() } } }
        switch provider {
        case .claude:
            socket?.send(.string(#"{"type":"CloseStream"}"#)) { _ in }
            later(2.5)
        case .codex:
            socket?.send(.string(#"{"type":"session.close"}"#)) { _ in }
            later(2.5)
        case .antigravity:
            flushAgy(force: true)
            agyCall("EndAudioSession", ["sessionId": agySession, "lastSequenceNumber": agySeq])
            later(3)
        case .apple:
            appleRequest?.endAudio()
            later(0.8)
        }
    }

    // MARK: - Session

    private func begin(client: String) {
        transcript = ""
        stopping = false
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0 else {
            emit("error", message: L("没有找到可用的麦克风", "No microphone found."))
            return
        }
        converter = AVAudioConverter(from: format, to: pcmFormat)
        var note = ""
        switch client.lowercased() {
        case "codex":
            if let auth = Self.codexAuth() { connect(.codex) { self.openCodex(auth) } } else { note = L("没找到 Codex 登录，已改用苹果本机识别", "Not signed in to Codex. Using Apple's on-device dictation instead."); useApple() }
        case "agy", "antigravity":
            if let hub = Self.antigravityHub() { agy = hub; connect(.antigravity) { self.openAgy() } } else { note = L("Antigravity 没在运行，已改用苹果本机识别", "Antigravity isn't running. Using Apple's on-device dictation instead."); useApple() }
        default:
            if let token = Self.claudeToken() { connect(.claude) { self.openClaude(token: token) } } else { note = L("没找到 Claude Code 登录，已改用苹果本机识别", "Not signed in to Claude Code. Using Apple's on-device dictation instead."); useApple() }
        }
        input.installTap(onBus: 0, bufferSize: 2048, format: format) { [weak self] buffer, _ in
            self?.feed(buffer)
        }
        do {
            engine.prepare()
            try engine.start()
        } catch {
            emit("error", message: L("麦克风启动失败：\(error.localizedDescription)", "Couldn't start the microphone: \(error.localizedDescription)"))
            teardown()
            return
        }
        running = true
        emit("listening", message: note)
    }

    private func connect(_ p: Provider, _ open: () -> Void) {
        generation += 1
        provider = p
        heard = false
        linkOpen = false
        pendingAudio = []
        open()
    }

    private func useApple() {
        generation += 1
        provider = .apple
        startApple()
    }

    private func feed(_ buffer: AVAudioPCMBuffer) {
        if provider == .apple {
            appleRequest?.append(buffer)
            return
        }
        guard let converter else { return }
        let ratio = pcmFormat.sampleRate / buffer.format.sampleRate
        let capacity = AVAudioFrameCount(Double(buffer.frameLength) * ratio) + 32
        guard let out = AVAudioPCMBuffer(pcmFormat: pcmFormat, frameCapacity: capacity) else { return }
        var consumed = false
        var err: NSError?
        converter.convert(to: out, error: &err) { _, status in
            if consumed { status.pointee = .noDataNow; return nil }
            consumed = true
            status.pointee = .haveData
            return buffer
        }
        guard err == nil, out.frameLength > 0, let ch = out.int16ChannelData else { return }
        let data = Data(bytes: ch[0], count: Int(out.frameLength) * 2)
        DispatchQueue.main.async {
            guard self.provider != .apple else { return }
            if self.linkOpen { self.sendAudio(data) } else { self.pendingAudio.append(data) }
        }
    }

    private func sendAudio(_ data: Data) {
        switch provider {
        case .claude: socket?.send(.data(data)) { _ in }
        case .codex: socket?.send(.string(#"{"type":"audio.append","audio":"\#(data.base64EncodedString())"}"#)) { _ in }
        case .antigravity:
            agyChunk.append(data)
            flushAgy(force: false)
        case .apple: break
        }
    }

    private func linkReady() {
        linkOpen = true
        for chunk in pendingAudio { sendAudio(chunk) }
        pendingAudio = []
    }

    private func finish() {
        guard running else { return }
        teardown()
        emit("stopped", text: transcript)
    }

    private func teardown() {
        generation += 1
        running = false
        stopping = false
        if engine.isRunning {
            engine.inputNode.removeTap(onBus: 0)
            engine.stop()
        }
        closeLinks()
        appleTask?.cancel()
        appleTask = nil
        appleRequest = nil
    }

    private func closeLinks() {
        keepAlive?.invalidate()
        keepAlive = nil
        socket?.cancel(with: .normalClosure, reason: nil)
        socket = nil
        agyStream?.invalidateAndCancel()
        agyStream = nil
        linkOpen = false
        pendingAudio = []
    }

    private func emit(_ state: String, text: String = "", message: String = "") {
        onEvent?(state, text, provider.rawValue, message)
    }

    private func show(_ text: String) {
        heard = true
        transcript = text
        emit("text", text: text)
    }

    /// The service could not be used (signed out, blocked, closed, changed): use Apple's.
    private func fallBackToApple() {
        guard provider != .apple, running, !stopping, !heard else { return }
        let name = Self.names[provider] ?? ""
        closeLinks()
        useApple()
        emit("listening", message: L("\(name) 语音暂时连不上，已改用苹果本机识别", "Can't reach \(name) voice right now. Using Apple's on-device dictation instead."))
    }

    // MARK: - Claude dictation

    /// The Claude Code login saved in the keychain; nil when missing or expired.
    static func claudeToken() -> String? {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/security")
        p.arguments = ["find-generic-password", "-s", "Claude Code-credentials", "-w"]
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = Pipe()
        do { try p.run() } catch { return nil }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        guard let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let oauth = json["claudeAiOauth"] as? [String: Any],
              let token = oauth["accessToken"] as? String, !token.isEmpty else { return nil }
        if let exp = oauth["expiresAt"] as? Double, exp <= Date().timeIntervalSince1970 * 1000 { return nil }
        return token
    }

    private func openClaude(token: String) {
        var comps = URLComponents(string: "wss://api.anthropic.com/api/ws/speech_to_text/voice_stream")!
        comps.queryItems = [
            URLQueryItem(name: "encoding", value: "linear16"),
            URLQueryItem(name: "sample_rate", value: "16000"),
            URLQueryItem(name: "channels", value: "1"),
            URLQueryItem(name: "endpointing_ms", value: "300"),
            URLQueryItem(name: "utterance_end_ms", value: "1000"),
            URLQueryItem(name: "language", value: "zh"),
            // Streams the words while you speak (the whole text so far, every ~0.2 s).
            URLQueryItem(name: "use_conversation_engine", value: "true"),
        ]
        var req = URLRequest(url: comps.url!)
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        req.setValue("cli", forHTTPHeaderField: "x-app")
        req.setValue("claude-cli (external, edgedock)", forHTTPHeaderField: "User-Agent")
        let task = URLSession.shared.webSocketTask(with: req)
        socket = task
        task.resume()
        task.send(.string(#"{"type":"KeepAlive"}"#)) { [weak self] error in
            DispatchQueue.main.async {
                guard let self, self.socket === task else { return }
                if error != nil { self.fallBackToApple(); return }
                self.linkReady()
            }
        }
        keepAlive = Timer.scheduledTimer(withTimeInterval: 8, repeats: true) { _ in
            task.send(.string(#"{"type":"KeepAlive"}"#)) { _ in }
        }
        receive(task) { [weak self] msg in self?.handleClaude(msg) }
    }

    private func receive(_ task: URLSessionWebSocketTask, _ handle: @escaping ([String: Any]) -> Void) {
        task.receive { [weak self] result in
            DispatchQueue.main.async {
                guard let self, self.socket === task else { return }
                switch result {
                case .success(.string(let text)):
                    if let msg = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any] { handle(msg) }
                    self.receive(task, handle)
                case .success:
                    self.receive(task, handle)
                case .failure:
                    if self.stopping { self.finish() } else { self.fallBackToApple() }
                }
            }
        }
    }

    private func handleClaude(_ msg: [String: Any]) {
        switch msg["type"] as? String ?? "" {
        case "TranscriptText", "TranscriptInterim":
            // Each message is the whole text so far (later ones may correct earlier words).
            if let text = msg["data"] as? String, !text.isEmpty { show(text) }
        case "TranscriptStreamEnd":
            if stopping { finish() }
        case "TranscriptError", "error":
            fallBackToApple()
        default:
            break
        }
    }

    // MARK: - Codex dictation

    /// The Codex (ChatGPT) login Codex keeps on this Mac; nil when missing or expired.
    static func codexAuth() -> (token: String, account: String)? {
        let url = URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent(".codex/auth.json")
        guard let data = try? Data(contentsOf: url),
              let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let tokens = json["tokens"] as? [String: Any],
              let token = tokens["access_token"] as? String, !token.isEmpty else { return nil }
        // The token is a JWT: skip it once it has expired (Codex refreshes it on its next run).
        let parts = token.split(separator: ".")
        if parts.count > 1 {
            var b64 = String(parts[1]).replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
            while b64.count % 4 != 0 { b64 += "=" }
            if let payload = Data(base64Encoded: b64),
               let claims = try? JSONSerialization.jsonObject(with: payload) as? [String: Any],
               let exp = claims["exp"] as? Double, exp <= Date().timeIntervalSince1970 { return nil }
        }
        return (token, tokens["account_id"] as? String ?? "")
    }

    private func openCodex(_ auth: (token: String, account: String)) {
        segments = []
        var req = URLRequest(url: URL(string: "wss://chatgpt.com/backend-api/dictation/stream?dictation_surface=composer&client_type=desktop")!)
        req.setValue("Bearer \(auth.token)", forHTTPHeaderField: "Authorization")
        if !auth.account.isEmpty { req.setValue(auth.account, forHTTPHeaderField: "ChatGPT-Account-Id") }
        req.setValue("chatgpt-dictation, codex-desktop", forHTTPHeaderField: "Sec-WebSocket-Protocol")
        req.setValue("zh-CN", forHTTPHeaderField: "Accept-Language")
        let task = URLSession.shared.webSocketTask(with: req)
        socket = task
        task.resume()
        let start: [String: Any] = [
            "type": "session.start",
            "dictation_session_id": UUID().uuidString.lowercased(),
            "attempt_id": UUID().uuidString.lowercased(),
            "config": [
                "language": "zh", "input_audio_format": "pcm16", "sample_rate_hz": 16000, "num_channels": 1,
                "max_buffer_size_bytes": 4_194_304, "max_utterance_duration_ms": 30000, "session_ttl_ms": 300_000,
                "provider_mode": "streaming_sse", "transcript_delivery_mode": "segment",
                "vad": ["type": "server_vad", "threshold": 0.5, "prefix_padding_ms": 300, "silence_duration_ms": 500],
            ] as [String: Any],
        ]
        let body = String(data: (try? JSONSerialization.data(withJSONObject: start)) ?? Data(), encoding: .utf8) ?? "{}"
        task.send(.string(body)) { [weak self] error in
            if error != nil { DispatchQueue.main.async { if self?.socket === task { self?.fallBackToApple() } } }
        }
        receive(task) { [weak self] msg in self?.handleCodex(msg) }
    }

    private func handleCodex(_ msg: [String: Any]) {
        switch msg["type"] as? String ?? "" {
        case "session.started":
            linkReady()
        case "transcript.delta", "transcript.segment", "transcript.final":
            // Each one is that utterance's whole text so far.
            guard let id = msg["utterance_id"] as? String, let text = msg["text"] as? String else { return }
            if let i = segments.firstIndex(where: { $0.id == id }) { segments[i].text = text } else { segments.append((id, text)) }
            show(Self.join(segments.map(\.text)))
        case "session.updated":
            if stopping, let s = msg["session"] as? [String: Any], s["status"] as? String == "closed" { finish() }
        case "transcript.failed":
            fallBackToApple()
        case "session.error":
            if msg["fatal"] as? Bool == true { if stopping { finish() } else { fallBackToApple() } }
        default:
            break
        }
    }

    // MARK: - Antigravity dictation

    /// The local service of the running Antigravity app, from the file it leaves for its own
    /// `agy` command line; nil when Antigravity is not running.
    static func antigravityHub() -> (port: Int, token: String)? {
        let dir = URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent(".gemini/antigravity/daemon")
        let files = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
        let hubs = files.filter { $0.lastPathComponent.hasPrefix("hub_") && $0.pathExtension == "json" }
            .sorted { a, b in
                let da = (try? a.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                let db = (try? b.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                return da > db
            }
        for url in hubs {
            guard let data = try? Data(contentsOf: url),
                  let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let port = json["httpPort"] as? Int,
                  let token = json["csrfToken"] as? String, !token.isEmpty else { continue }
            if let pid = json["pid"] as? Int32, kill(pid, 0) != 0 { continue }
            return (port, token)
        }
        return nil
    }

    private func agyRequest(_ method: String) -> URLRequest? {
        guard let agy else { return nil }
        var req = URLRequest(url: URL(string: "http://127.0.0.1:\(agy.port)/exa.language_server_pb.LanguageServerService/\(method)")!)
        req.httpMethod = "POST"
        req.setValue(agy.token, forHTTPHeaderField: "x-codeium-csrf-token")
        return req
    }

    private func openAgy() {
        agySession = ""
        agyBuffer = Data()
        agyChunk = Data()
        agySeq = 0
        agyDone = ""
        agyLive = ""
        guard var req = agyRequest("StreamAudioTranscription") else { fallBackToApple(); return }
        let start: [String: Any] = ["mimeType": "audio/pcm;rate=16000", "continuous": true,
                                    "languageCodes": ["zh-CN"], "languageCodesExplicit": true]
        let body = (try? JSONSerialization.data(withJSONObject: start)) ?? Data()
        // Connect streaming: one envelope (flag byte + big-endian length) per message.
        var envelope = Data([0])
        var len = UInt32(body.count).bigEndian
        envelope.append(Data(bytes: &len, count: 4))
        envelope.append(body)
        req.httpBody = envelope
        req.setValue("application/connect+json", forHTTPHeaderField: "Content-Type")
        req.setValue("1", forHTTPHeaderField: "Connect-Protocol-Version")
        req.timeoutInterval = 330
        let session = URLSession(configuration: .ephemeral, delegate: self, delegateQueue: .main)
        agyStream = session
        session.dataTask(with: req).resume()
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        guard session === agyStream else { return }
        if let http = dataTask.response as? HTTPURLResponse, http.statusCode != 200 { fallBackToApple(); return }
        agyBuffer.append(data)
        while agyBuffer.count >= 5 {
            let bytes = [UInt8](agyBuffer.prefix(5))
            let n = Int(bytes[1]) << 24 | Int(bytes[2]) << 16 | Int(bytes[3]) << 8 | Int(bytes[4])
            guard agyBuffer.count >= 5 + n else { break }
            let payload = agyBuffer.subdata(in: agyBuffer.startIndex + 5 ..< agyBuffer.startIndex + 5 + n)
            agyBuffer = Data(agyBuffer.dropFirst(5 + n))
            let msg = (try? JSONSerialization.jsonObject(with: payload) as? [String: Any]) ?? [:]
            if bytes[0] & 2 != 0 {
                // End of stream; an error here before anything was heard means it cannot be used.
                if msg["error"] != nil { fallBackToApple() } else if stopping { finish() }
                continue
            }
            handleAgy(msg)
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard session === agyStream else { return }
        if stopping { finish() } else { fallBackToApple() }
    }

    private func handleAgy(_ msg: [String: Any]) {
        if let ready = msg["ready"] as? [String: Any] {
            agySession = ready["sessionId"] as? String ?? ""
            linkReady()
        } else if let t = msg["transcription"] as? [String: Any] {
            let text = t["text"] as? String ?? ""
            if t["isFinal"] as? Bool == true {
                agyDone = Self.join([agyDone, text])
                agyLive = ""
            } else {
                agyLive = text
            }
            show(Self.join([agyDone, agyLive]))
        } else if msg["complete"] != nil {
            if stopping { finish() }
        }
    }

    /// Sends the gathered audio in ~0.1 s chunks, numbered in order.
    private func flushAgy(force: Bool) {
        while agyChunk.count >= 3200 || (force && !agyChunk.isEmpty) {
            let n = min(3200, agyChunk.count)
            let part = agyChunk.prefix(n)
            agyChunk = Data(agyChunk.dropFirst(n))
            agySeq += 1
            agyCall("SendAudioChunk", ["sessionId": agySession, "data": part.base64EncodedString(), "sequenceNumber": agySeq])
        }
    }

    private func agyCall(_ method: String, _ body: [String: Any]) {
        guard var req = agyRequest(method), let stream = agyStream else { return }
        req.httpBody = try? JSONSerialization.data(withJSONObject: body)
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        stream.dataTask(with: req) { _, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode != 200 {
                DispatchQueue.main.async { self.fallBackToApple() }
            }
        }.resume()
    }

    /// Joins pieces of text: Chinese runs on directly, other languages get a space.
    static func join(_ parts: [String]) -> String {
        parts.map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }.reduce("") { acc, next in
            guard let last = acc.unicodeScalars.last, let first = next.unicodeScalars.first else { return acc + next }
            let cjk = { (s: Unicode.Scalar) in (0x2E80...0x9FFF).contains(s.value) || (0xFF00...0xFFEF).contains(s.value) }
            return acc + (cjk(last) || cjk(first) ? "" : " ") + next
        }
    }

    // MARK: - Apple speech

    private func startApple() {
        let gen = generation
        SFSpeechRecognizer.requestAuthorization { status in
            DispatchQueue.main.async {
                guard self.generation == gen else { return }
                guard status == .authorized else {
                    self.emit("error", message: L("没有语音识别权限：请在 系统设置 › 隐私与安全性 › 语音识别 里允许 EdgeDock", "No speech recognition access. Allow EdgeDock in System Settings › Privacy & Security › Speech Recognition."))
                    self.teardown()
                    return
                }
                let recognizer = SFSpeechRecognizer(locale: Locale(identifier: "zh-CN"))
                guard let recognizer, recognizer.isAvailable else {
                    self.emit("error", message: L("本机语音识别不可用", "On-device speech recognition isn't available."))
                    self.teardown()
                    return
                }
                let request = SFSpeechAudioBufferRecognitionRequest()
                request.shouldReportPartialResults = true
                if recognizer.supportsOnDeviceRecognition { request.requiresOnDeviceRecognition = true }
                self.recognizer = recognizer
                self.appleRequest = request
                self.appleTask = recognizer.recognitionTask(with: request) { [weak self] result, _ in
                    guard let self, let result else { return }
                    DispatchQueue.main.async {
                        guard self.generation == gen else { return }
                        self.show(result.bestTranscription.formattedString)
                    }
                }
            }
        }
    }
}
