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
    func labels() -> String { things(settings).filter { !$0.label.isEmpty && $0.type != .staticText }.prefix(40).map { "\($0.label)[\($0.type.rawValue)\($0.selected ? ", chosen" : "")]" }.joined(separator: " | ") }
    /// A row or a button of the page whose name is one of these, begins with it, or has it somewhere.
    func find(_ names: [String]) -> Thing? {
        // The title of a page and its search field lie over the rows at both ends.
        let shown = 135...(settings.frame.height - 125)
        let rows = things(settings).filter { ($0.type == .cell || $0.type == .button) && $0.frame.width > 4 && shown.contains($0.frame.midY) }
        for name in names { if let one = rows.first(where: { $0.label == name || $0.id == name }) { return one } }
        for name in names { if let one = rows.first(where: { $0.label.hasPrefix(name + ",") || $0.label.hasPrefix(name + " ") }) { return one } }
        for name in names { if let one = rows.first(where: { $0.label.contains(name) }) { return one } }
        return nil
    }
    @discardableResult func go(_ names: [String], scrolls: Int = 6) -> Bool {
        for n in 0...scrolls {
            if var one = find(names) {
                // A tap on a page that still moves only stops it.
                for _ in 0..<10 {
                    rest(0.4)
                    guard let next = find(names) else { break }
                    if next.frame == one.frame { break }
                    one = next
                }
                note("  taps \"\(one.label)\" at \(Int(one.middle.x)),\(Int(one.middle.y))"); tap(one.middle); rest(2); return true
            }
            if n < scrolls { settings.swipeUp(velocity: 900); rest(0.7) }
        }
        note("  NO \(names) among \(labels())"); shot("missing"); return false
    }
    func testAdd() {
        continueAfterFailure = true
        settings.launch(); rest(3)
        guard go(["General"]) else { return }
        for _ in 0..<3 where find(["Keyboards"]) == nil { go(["Keyboard"]) }
        guard go(["Keyboards"], scrolls: 0) else { return }
        shot("keyboards")
        // Each as "language|its other names>keyboard|its other names".
        for wanted in (env["ADD"] ?? "").split(separator: ";").map(String.init) {
            let parts = wanted.split(separator: ">").map { $0.split(separator: "|").map(String.init) }
            note("  adds \(wanted)")
            guard go(["Add New Keyboard", "Add New Keyboard...", "Add New Keyboard…"]) else { return }
            rest(1)
            guard go(parts[0], scrolls: 60) else { settings.terminate(); return }
            rest(1.5); shot("chosen"); note("  the page: \(labels())")
            // A language with more than one keyboard has a page of them, on which none or the usual one is marked. The only
            // one of a language is added at once.
            if find(["Add New Keyboard"]) == nil {
                if parts.count > 1 {
                    if let row = find(parts[1]) {
                        if !row.selected { note("  chooses \"\(row.label)\""); tap(row.middle); rest(1); shot("marked") }
                    } else { note("  NO \(parts[1])") }
                }
                let top = things(settings).filter { $0.type == .button && $0.frame.midY < 135 && $0.frame.midX > settings.frame.width / 2 }
                if let done = top.first(where: { ["Done", "Add", "Confirm"].contains($0.label) }) ?? top.last { note("  presses \"\(done.label)\""); tap(done.middle); rest(2) } else { note("  no button to press: \(labels())") }
            }
            shot("added")
        }
        note("  the keyboards: \(labels())")
        settings.terminate()
    }
}
