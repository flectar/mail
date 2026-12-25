import XCTest

final class OwnTests: XCTestCase {
    let out = ProcessInfo.processInfo.environment["OUT"]!
    let app = XCUIApplication()
    var picture = 0
    typealias Step = [Any]
    func note(_ s: String) {
        let line = "\(s)\n", path = out + "/log.txt"
        if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() } else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
    }
    func start(_ what: String, _ env: [String: String] = [:]) {
        continueAfterFailure = true
        app.launchEnvironment = env; app.launchEnvironment["OUT"] = out
        note("\n===== \(what)"); app.launch(); rest(1.5)
    }
    func rest(_ s: TimeInterval) { Thread.sleep(forTimeInterval: s) }
    /// A place in the text, as the app lays it out.
    func at(_ n: Double) -> CGPoint { let i = Int(n); return CGPoint(x: 20 + (Double(i % 24) + n - Double(i)) * 14, y: 150 + Double(i / 24) * 30 + 12) }
    func press(_ at: Double, _ p: CGPoint, _ held: Double = 0.06) -> [Step] { [["down", at, p.x, p.y], ["up", at + held]] }
    func drag(_ at: Double, _ from: CGPoint, holds: Double, to: CGPoint, takes: Double, rests: Double = 0.3) -> [Step] {
        var steps: [Step] = [["down", at, from.x, from.y]]
        let count = max(2, Int(takes * 60))
        for i in 1...count { let part = Double(i) / Double(count); steps.append(["move", at + holds + takes * part, Double(from.x) + Double(to.x - from.x) * part, Double(from.y) + Double(to.y - from.y) * part]) }
        return steps + [["up", at + holds + takes + rests]]
    }
    func step(_ what: String, wait: TimeInterval = 1.5, _ steps: [Step]) {
        note("--- \(what)")
        var problem: NSError?
        if !fingers(steps, &problem) { note("    NO: \(problem.map { "\($0)" } ?? "?")") }
        show(wait)
    }
    func show(_ wait: TimeInterval) {
        rest(wait); picture += 1
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: out + "/\(name.filter(\.isLetter))-\(String(format: "%02d", picture)).png"))
        let items = app.menuItems.allElementsBoundByIndex.map { "\($0.label) at \(Int($0.frame.minX)),\(Int($0.frame.minY)) \(Int($0.frame.width))x\(Int($0.frame.height))" }
        note("    on the screen: \(items.isEmpty ? "no menu" : items.joined(separator: " | "))")
    }
    func choose(_ title: String) {
        note("--- \(title) is chosen")
        let item = app.menuItems[title].firstMatch
        if item.exists { let f = item.frame; var p: NSError?; _ = fingers(press(0, CGPoint(x: f.midX, y: f.midY)), &p) } else { note("    NO \(title) there") }
        show(1.5)
        let board = XCUIApplication(bundleIdentifier: "com.apple.springboard").alerts.firstMatch
        if board.exists { note("    AN ALERT: \(board.label)"); board.buttons.element(boundBy: 0).tap() }
    }
    /// The entry for plain text in five ways: which title shows, and whether iOS asks before the text of another app is read.
    func plain(_ way: String) {
        start("plain paste as \(way)", ["PLAIN": way])
        step("a tap at 7", wait: 2.5, press(0, at(7)))
        step("a second one", press(0, at(7)))
        let items = app.menuItems.allElementsBoundByIndex
        guard let n = items.firstIndex(where: { $0.label == "Paste" }), n + 1 < items.count else { return note("    NO entry behind Paste") }
        note("--- the one behind Paste is chosen: \"\(items[n + 1].label)\"")
        let f = items[n + 1].frame; var p: NSError?; _ = fingers(press(0, CGPoint(x: f.midX, y: f.midY)), &p)
        show(1.5)
        let board = XCUIApplication(bundleIdentifier: "com.apple.springboard").alerts.firstMatch
        note(board.exists ? "    AN ALERT: \(board.label)" : "    no alert")
        if board.exists { board.buttons.element(boundBy: 0).tap(); rest(1) }
    }
    func testA() { plain("command") }
    func testB() { plain("command-empty") }
    func testC() { plain("action") }
    func testD() { plain("action-empty") }
    func testE() { plain("own") }
}
