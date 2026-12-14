import AVFoundation
import Foundation
import Speech

/// Voice input for the chat box. Speech goes to Claude Code's own dictation service (the
/// `/voice` feature, signed in with the Claude Code login on this Mac); if that cannot be
/// reached, Apple's speech recognition takes over. Text is reported as it is recognised.
final class VoiceInput: NSObject {
    enum Provider: String { case claude, apple }

    /// (state, text, provider, message): state is listening / text / stopped / error.
    var onEvent: ((String, String, String, String) -> Void)?

    private let engine = AVAudioEngine()
    private var converter: AVAudioConverter?
    private let pcmFormat = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16000, channels: 1, interleaved: true)!
    private var provider: Provider = .claude
    private var running = false
    private var stopping = false

    // Claude
    private var socket: URLSessionWebSocketTask?
    private var keepAlive: Timer?
    private var claudeHeard = false
    private var pendingAudio: [Data] = []
    private var socketOpen = false

    // Apple
    private var recognizer: SFSpeechRecognizer?
    private var appleRequest: SFSpeechAudioBufferRecognitionRequest?
    private var appleTask: SFSpeechRecognitionTask?

    private var transcript = ""

    func toggle() { running && !stopping ? stop() : start() }

    func start() {
        // Still wrapping up the last one: drop its tail and start fresh.
        if running && stopping { teardown() }
        guard !running else { return }
        AVCaptureDevice.requestAccess(for: .audio) { granted in
            DispatchQueue.main.async {
                guard granted else {
                    self.emit("error", message: "没有麦克风权限：请在 系统设置 › 隐私与安全性 › 麦克风 里允许 VibePlan Studio")
                    return
                }
                self.begin()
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
        switch provider {
        case .claude:
            socket?.send(.string(#"{"type":"CloseStream"}"#)) { _ in }
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.5) { self.finish() }
        case .apple:
            appleRequest?.endAudio()
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { self.finish() }
        }
    }

    // MARK: - Session

    private func begin() {
        transcript = ""
        claudeHeard = false
        pendingAudio = []
        socketOpen = false
        stopping = false
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0 else {
            emit("error", message: "没有找到可用的麦克风")
            return
        }
        converter = AVAudioConverter(from: format, to: pcmFormat)
        if let token = Self.claudeToken() {
            provider = .claude
            openClaude(token: token)
        } else {
            provider = .apple
            startApple()
        }
        input.installTap(onBus: 0, bufferSize: 2048, format: format) { [weak self] buffer, _ in
            self?.feed(buffer)
        }
        do {
            engine.prepare()
            try engine.start()
        } catch {
            emit("error", message: "麦克风启动失败：\(error.localizedDescription)")
            teardown()
            return
        }
        running = true
        emit("listening")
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
            if self.socketOpen {
                self.socket?.send(.data(data)) { _ in }
            } else if self.provider == .claude {
                self.pendingAudio.append(data)
            }
        }
    }

    private func finish() {
        guard running else { return }
        teardown()
        emit("stopped", text: transcript)
    }

    private func teardown() {
        running = false
        stopping = false
        if engine.isRunning {
            engine.inputNode.removeTap(onBus: 0)
            engine.stop()
        }
        keepAlive?.invalidate()
        keepAlive = nil
        socket?.cancel(with: .normalClosure, reason: nil)
        socket = nil
        socketOpen = false
        appleTask?.cancel()
        appleTask = nil
        appleRequest = nil
    }

    private func emit(_ state: String, text: String = "", message: String = "") {
        onEvent?(state, text, provider.rawValue, message)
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
        req.setValue("claude-cli (external, vibeplan)", forHTTPHeaderField: "User-Agent")
        let task = URLSession.shared.webSocketTask(with: req)
        socket = task
        task.resume()
        task.send(.string(#"{"type":"KeepAlive"}"#)) { [weak self] error in
            DispatchQueue.main.async {
                guard let self, self.socket === task else { return }
                if error != nil { self.fallBackToApple(); return }
                self.socketOpen = true
                for chunk in self.pendingAudio { task.send(.data(chunk)) { _ in } }
                self.pendingAudio = []
            }
        }
        keepAlive = Timer.scheduledTimer(withTimeInterval: 8, repeats: true) { _ in
            task.send(.string(#"{"type":"KeepAlive"}"#)) { _ in }
        }
        receive(task)
    }

    private func receive(_ task: URLSessionWebSocketTask) {
        task.receive { [weak self] result in
            DispatchQueue.main.async {
                guard let self, self.socket === task else { return }
                switch result {
                case .success(.string(let text)):
                    self.handleClaude(text)
                    self.receive(task)
                case .success:
                    self.receive(task)
                case .failure:
                    // Closed before it ever answered (signed out, blocked, changed): use Apple's.
                    if !self.claudeHeard && self.running && !self.stopping { self.fallBackToApple() }
                }
            }
        }
    }

    private func handleClaude(_ raw: String) {
        guard let msg = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any],
              let type = msg["type"] as? String else { return }
        switch type {
        case "TranscriptText", "TranscriptInterim":
            claudeHeard = true
            let text = (msg["data"] as? String) ?? ""
            guard !text.isEmpty else { return }
            // Each message is the whole text so far (later ones may correct earlier words).
            transcript = text
            emit("text", text: transcript)
        case "TranscriptStreamEnd":
            if stopping { finish() }
        case "TranscriptError", "error":
            if !claudeHeard && running && !stopping { fallBackToApple() }
        default:
            break
        }
    }

    private func fallBackToApple() {
        guard provider == .claude else { return }
        keepAlive?.invalidate()
        keepAlive = nil
        socket?.cancel(with: .normalClosure, reason: nil)
        socket = nil
        socketOpen = false
        pendingAudio = []
        provider = .apple
        startApple()
        emit("listening", message: "Claude 语音暂时连不上，已改用苹果本机识别")
    }

    // MARK: - Apple speech

    private func startApple() {
        SFSpeechRecognizer.requestAuthorization { status in
            DispatchQueue.main.async {
                guard status == .authorized else {
                    self.emit("error", message: "没有语音识别权限：请在 系统设置 › 隐私与安全性 › 语音识别 里允许 VibePlan Studio")
                    self.teardown()
                    return
                }
                let recognizer = SFSpeechRecognizer(locale: Locale(identifier: "zh-CN"))
                guard let recognizer, recognizer.isAvailable else {
                    self.emit("error", message: "本机语音识别不可用")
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
                        self.transcript = result.bestTranscription.formattedString
                        self.emit("text", text: self.transcript)
                    }
                }
            }
        }
    }
}
