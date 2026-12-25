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
    func menu(_ inside: String) {
        start("the menu, the view over the text \(inside == "1" ? "answers for a point while it is asked for" : "is never there for a point")", ["INSIDE": inside])
        step("a tap at 7", wait: 2.5, press(0, at(7)))
        step("a second one", press(0, at(7)))
        step("a tap at 30, with the menu open", press(0, at(30)))
        step("a second one", press(0, at(30)))
        step("a third one, with the menu open", press(0, at(30)))
        step("a fourth one", press(0, at(30)))
        step("a drag on the text, with the menu open", drag(0, at(30), holds: 0.02, to: at(60), takes: 0.4))
        step("a tap at 7", press(0, at(7)))
        step("a second one", press(0, at(7)))
        choose("Select All"); choose("Copy")
        step("a tap at 7, on the selection", press(0, at(7)))
        step("a tap at 7, on the selection", press(0, at(7)))
        choose("Paste")
        step("a tap at 7, on the selection", press(0, at(7)))
        step("a tap on the page below, with the menu open", press(0, CGPoint(x: 200, y: 420)))
    }
    func testMenuShut() { menu("0") }
    func testMenuInside() { menu("1") }
    func testReading() {
        start("the pasteboard, read by a button")
        app.buttons["Read"].tap(); show(2)
        let board = XCUIApplication(bundleIdentifier: "com.apple.springboard").alerts.firstMatch
        note("    an alert: \(board.exists ? board.label : "none")")
        if board.exists { board.buttons.element(boundBy: 0).tap() }
    }
    func handles(_ bare: String) {
        start("handles and cursor of the system, \(bare == "1" ? "the handles alone" : "all of them")", ["HANDLES": "1", "BARE": bare])
        step("a tap at 7", wait: 2.5, press(0, at(7)))
        app.buttons["Look"].tap(); show(0.5)
        app.buttons["Words"].tap(); show(1)
        app.buttons["Look"].tap(); show(0.5)
        app.buttons["Lines"].tap(); show(1)
        app.buttons["Look"].tap(); show(0.5)
        step("a tap on the handle at the end", press(0, CGPoint(x: at(58).x, y: at(58).y + 16)))
        step("a tap at 7", press(0, at(7)))
        step("a second one", press(0, at(7)))
        choose("Select All")
        app.buttons["Look"].tap(); show(0.5)
    }
    func testHandlesAll() { handles("0") }
    func testHandlesBare() { handles("1") }
    func loupe(_ from: String) {
        start("a loupe from \(from)", ["LOUPE": from, "HANDLES": "1", "BARE": "1"])
        step("a tap at 7", wait: 2.5, press(0, at(7)))
        note("    held at \(Date().timeIntervalSince1970)")
        step("held for 2.5 s at 30, then on to 42", drag(0, at(30), holds: 2.5, to: at(42), takes: 1.5, rests: 2))
    }
    func testLoupeOfNothing() { loupe("nothing") }
    func testLoupeOfCursor() { loupe("cursor") }
}
