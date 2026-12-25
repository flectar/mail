// Adds keyboards of other languages in the Settings app, as a person does.
import XCTest

final class KeyboardTests: XCTestCase {
    let env = ProcessInfo.processInfo.environment
    var out: String { env["OUT"]! }
    let settings = XCUIApplication(bundleIdentifier: "com.apple.Preferences")
    var picture = 0
    func note(_ s: String) { append(s, to: out) }
    func rest(_ s: TimeInterval) { Thread.sleep(forTimeInterval: s) }
    func shot(_ name: String) {
        picture += 1
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: out + "/\(String(format: "%02d", picture))-\(name).png"))
    }
    func labels() -> String { things(settings).filter { !$0.label.isEmpty }.map { "\($0.label)[\($0.type.rawValue)]" }.joined(separator: " | ") }
    /// A row or a button of the page whose name is one of these, begins with it, or has it somewhere.
    func find(_ names: [String]) -> Thing? {
        let bottom = settings.frame.height - 30
        let rows = things(settings).filter { ($0.type == .cell || $0.type == .button) && $0.frame.width > 4 && $0.frame.midY > 60 && $0.frame.midY < bottom }
        for name in names { if let one = rows.first(where: { $0.label == name || $0.id == name }) { return one } }
        for name in names { if let one = rows.first(where: { $0.label.hasPrefix(name + ",") || $0.label.hasPrefix(name + " ") }) { return one } }
        for name in names { if let one = rows.first(where: { $0.label.contains(name) }) { return one } }
        return nil
    }
    @discardableResult func go(_ names: [String], scrolls: Int = 6) -> Bool {
        for n in 0...scrolls {
            if let one = find(names) { note("  taps \"\(one.label)\""); tap(one.middle); rest(1.5); return true }
            if n < scrolls { settings.swipeUp(velocity: 900); rest(0.7) }
        }
        note("  NO \(names) among \(labels())"); shot("missing"); return false
    }
    func testAdd() {
        continueAfterFailure = true
        settings.launch(); rest(3)
        guard go(["General"]), go(["Keyboard"]), go(["Keyboards"]) else { return }
        shot("keyboards")
        for wanted in (env["ADD"] ?? "").split(separator: ";").map(String.init) {
            note("  adds \(wanted)")
            guard go(["Add New Keyboard", "Add New Keyboard...", "Add New Keyboard…"]) else { return }
            guard go(wanted.split(separator: "|").map(String.init), scrolls: 40) else { settings.terminate(); return }
            shot("chosen")
            // A language with more than one keyboard has a page of them, with the usual one marked.
            let top = things(settings).filter { $0.type == .button && $0.frame.midY < 130 && $0.frame.midX > settings.frame.width / 2 }
            if let done = top.first(where: { ["Done", "Add", "Confirm"].contains($0.label) }) ?? top.last { note("  presses \"\(done.label)\""); tap(done.middle); rest(1.5) } else { note("  no button to press: \(labels())") }
            shot("added")
        }
        note("  the keyboards: \(labels())")
        settings.terminate()
    }
}
