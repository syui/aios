// 耳 (Mac): マイクの音を、この機械の中で文字にして、標準出力に 1 行 1 つの JSON で出す (bin/aiear-serve.py が使う)
//   aiear-mac [LOCALE]           標準入力の on / off で、マイクを開けしめする (はじめは off。off のあいだは、マイクを開かない)
//   aiear-mac [LOCALE] FILE...   マイクのかわりに、音のファイルを聞く (ためす用。ほんものと同じ速さで流す)
// 出すもの: {"part": 聞いているとちゅうの文} と、話が切れたら {"text": 文, "from": はじまり, "to": おわり} (from と to は、いまの何 ms 前か)
//   と {"ready": true} (聞きはじめた)、{"error": わけ}
// 話が切れたと見るのは、音が QUIET のあいだ小さいとき。認識の字は 1 秒ごとにまとまって来るので、切れたら、そこまでを
// すぐ決めてもらう (finalize)。名前など、まちがえやすいことばは、環境変数 AIEAR_WORDS に空白で区切って
import AVFoundation
import Speech

let QUIET = Double(ProcessInfo.processInfo.environment["AIEAR_QUIET"] ?? "") ?? 0.5
let WORDS = (ProcessInfo.processInfo.environment["AIEAR_WORDS"] ?? "アイ").split(separator: " ").map(String.init)
/// 声と見る大きさ (まわりの音の、何倍か) と、その下の限り
let LOUD: Float = 3
let FLOOR: Float = 0.004

func put(_ v: [String: Any]) {
    guard let d = try? JSONSerialization.data(withJSONObject: v, options: [.sortedKeys, .withoutEscapingSlashes]) else { return }
    FileHandle.standardOutput.write(d + Data("\n".utf8))
}

func die(_ why: String) -> Never {
    put(["error": why])
    exit(1)
}

/// 聞いた音の大きさと、いつ声がしたか
final class Level: @unchecked Sendable {
    private let lock = NSLock()
    private var around: Float = 0.01
    private var heard = 0.0

    func add(_ b: AVAudioPCMBuffer) {
        guard let p = b.floatChannelData?[0], b.frameLength > 0 else { return }
        var e: Float = 0
        for i in 0..<Int(b.frameLength) { e += p[i] * p[i] }
        let v = (e / Float(b.frameLength)).squareRoot()
        lock.withLock {
            if v > max(around * LOUD, FLOOR) { heard = now() } else { around = around * 0.95 + v * 0.05 }
        }
    }

    var last: Double { lock.withLock { heard } }
}

func now() -> Double { ProcessInfo.processInfo.systemUptime }

/// 1 つの「聞いているあいだ」: 音を入れて、文を出す
@MainActor
final class Ear {
    let locale: Locale
    let level = Level()
    var engine: AVAudioEngine?
    var analyzer: SpeechAnalyzer?
    var feed: AsyncStream<AnalyzerInput>.Continuation?
    var tasks: [Task<Void, Never>] = []
    /// 決まった字と、まだ変わる字
    var done = "", loose = ""
    /// この話のはじまり (なければ nil) と、さいごに決めてもらったあとに声がしたか
    var began: Double?, asking = false

    init(_ l: Locale) { locale = l }

    var text: String { (done + loose).trimmingCharacters(in: .whitespacesAndNewlines) }

    func start(_ file: AVAudioFile?) async throws {
        let t = SpeechTranscriber(locale: locale, transcriptionOptions: [], reportingOptions: [.volatileResults, .fastResults], attributeOptions: [])
        if let r = try await AssetInventory.assetInstallationRequest(supporting: [t]) { try await r.downloadAndInstall() }
        guard let to = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [t]) else { throw Oops("no audio format for \(locale.identifier)") }
        let a = SpeechAnalyzer(modules: [t])
        let (stream, c) = AsyncStream.makeStream(of: AnalyzerInput.self)
        (analyzer, feed) = (a, c)
        (done, loose, began, asking) = ("", "", nil, false)
        let context = AnalysisContext()
        context.contextualStrings[.general] = WORDS
        try await a.setContext(context)
        tasks.append(Task {
            do {
                for try await r in t.results { self.came(String(r.text.characters), r.isFinal) }
            } catch { if !(error is CancellationError) { put(["error": "\(error)"]) } }
        })
        tasks.append(Task { while !Task.isCancelled { await self.look(); try? await Task.sleep(for: .milliseconds(30)) } })
        try await a.start(inputSequence: stream)
        if let file {
            tasks.append(Task.detached { await play(file, to, c, self.level) })
        } else {
            let e = AVAudioEngine(), from = e.inputNode.outputFormat(forBus: 0), level = self.level
            guard from.sampleRate > 0, let conv = AVAudioConverter(from: from, to: to) else { throw Oops("no microphone") }
            // 音は、音のスレッドで来る: @Sendable がないと、MainActor のものと見られて、そこで落ちる
            e.inputNode.installTap(onBus: 0, bufferSize: 2048, format: from) { @Sendable b, _ in
                level.add(b)
                if let o = convert(b, conv, to) { c.yield(AnalyzerInput(buffer: o)) }
            }
            try e.start()
            engine = e
        }
        put(["ready": true])
    }

    func stop() async {
        engine?.inputNode.removeTap(onBus: 0)
        engine?.stop()
        feed?.finish()
        tasks.forEach { $0.cancel() }
        tasks = []
        await analyzer?.cancelAndFinishNow()
        (engine, analyzer, feed) = (nil, nil, nil)
    }

    func came(_ s: String, _ final: Bool) {
        let old = text
        if final { (done, loose) = (done + s, "") } else { loose = s }
        if text != old, !text.isEmpty { put(["part": text]) }
    }

    /// 声がしたら話のはじまり。QUIET のあいだ静かなら、そこまでを決めてもらって、1 つの話として出す
    func look() async {
        let n = now(), last = level.last
        if began == nil, last > 0, n - last < 0.1 { began = last }
        guard let b = began, n - last > QUIET, !asking else { return }
        asking = true
        try? await analyzer?.finalize(through: nil)
        // 決まった字は、finalize が戻るのとほとんどいっしょに、べつの流れで来る
        for _ in 0..<20 where !loose.isEmpty || done.isEmpty { try? await Task.sleep(for: .milliseconds(10)) }
        let t = text, m = now()
        (done, loose, began, asking) = ("", "", level.last > last ? level.last : nil, false)
        if t.contains(where: { $0.isLetter || $0.isNumber }) { put(["text": t, "from": Int((m - b) * 1000), "to": Int((m - last) * 1000)]) }
    }
}

struct Oops: Error, CustomStringConvertible {
    let description: String
    init(_ s: String) { description = s }
}

func convert(_ b: AVAudioPCMBuffer, _ c: AVAudioConverter, _ to: AVAudioFormat) -> AVAudioPCMBuffer? {
    let n = AVAudioFrameCount(Double(b.frameLength) * to.sampleRate / b.format.sampleRate) + 32
    guard let o = AVAudioPCMBuffer(pcmFormat: to, frameCapacity: n) else { return nil }
    nonisolated(unsafe) var given = false
    nonisolated(unsafe) let b = b
    c.convert(to: o, error: nil) { _, s in
        s.pointee = given ? .noDataNow : .haveData
        defer { given = true }
        return given ? nil : b
    }
    return o.frameLength > 0 ? o : nil
}

/// ファイルを、ほんものと同じ速さで流す。おわったら 2 秒の無音を
func play(_ f: AVAudioFile, _ to: AVAudioFormat, _ c: AsyncStream<AnalyzerInput>.Continuation, _ level: Level) async {
    let from = f.processingFormat, step = AVAudioFrameCount(from.sampleRate / 20)
    guard let conv = AVAudioConverter(from: from, to: to) else { return }
    var left = 40
    while left > 0 {
        guard let b = AVAudioPCMBuffer(pcmFormat: from, frameCapacity: step) else { return }
        if f.framePosition < f.length { try? f.read(into: b, frameCount: step) } else {
            b.frameLength = step
            for ch in 0..<Int(from.channelCount) { b.floatChannelData?[ch].update(repeating: 0, count: Int(step)) }
            left -= 1
        }
        level.add(b)
        if let o = convert(b, conv, to) { c.yield(AnalyzerInput(buffer: o)) }
        try? await Task.sleep(for: .milliseconds(50))
    }
}

@main
struct Main {
    static func main() async {
        var args = Array(CommandLine.arguments.dropFirst())
        let locale = Locale(identifier: args.first.map { !$0.contains(".") && !$0.contains("/") } == true ? args.removeFirst() : "ja-JP")
        let ear = await Ear(locale)
        do {
            for p in args {
                try await ear.start(AVAudioFile(forReading: URL(fileURLWithPath: p)))
                let f = try AVAudioFile(forReading: URL(fileURLWithPath: p))
                try await Task.sleep(for: .seconds(Double(f.length) / f.processingFormat.sampleRate + 3))
                await ear.stop()
            }
            if !args.isEmpty { return }
            var on = false
            for try await l in FileHandle.standardInput.bytes.lines {
                let want = l.trimmingCharacters(in: .whitespaces) == "on"
                if want == on { continue }
                on = want
                if on {
                    guard await AVCaptureDevice.requestAccess(for: .audio) else { die("the microphone is not allowed (System Settings > Privacy & Security > Microphone)") }
                    try await ear.start(nil)
                } else { await ear.stop() }
            }
        } catch { die("\(error)") }
    }
}
