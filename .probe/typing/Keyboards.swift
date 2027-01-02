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
        // The title of a page and its search field lie over the rows at both ends. The page with all keyboards has
        // no such field, and its last row is the one that adds another.
        let all = things(settings)
        // Before iOS 26 the field stands under the title.
        let field = all.first { $0.type == .searchField && $0.frame.midY < 300 }
        let shown = (field.map { $0.frame.maxY + 14 } ?? 135)...(settings.frame.height - (names[0].hasPrefix("Add New") ? 40 : 125))
        let rows = all.filter { ($0.type == .cell || $0.type == .button) && $0.frame.width > 4 && shown.contains($0.frame.midY) }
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
            if n < scrolls { if scrolls > 6 { scroll(to: names) } else { settings.swipeUp(velocity: 900); rest(0.7) } }
        }
        note("  NO \(names) among \(labels())"); shot("missing"); return false
    }
    /// Scrolls a long list towards the row with one of these names. The list knows where each row is, also above and
    /// below what it shows, and a slow Mac can scroll farther than the finger goes. It stops there before the finger lifts.
    func scroll(to names: [String]) {
        let row = things(settings).first { $0.type == .cell && $0.frame.width > 4 && names.contains($0.label) }
        let way = min(max((row?.frame.midY ?? 9999) - settings.frame.height / 2, -420), 420)
        var steps: [[Any]] = [["down", 0.0, 196.0, 480 + way / 2]]
        for i in 1...20 { steps.append(["move", Double(i) * 0.03, 196.0, 480 + way / 2 - way * CGFloat(i) / 20]) }
        steps.append(["up", 1.0]); var e: NSError?; _ = fingers(steps, &e); rest(0.5)
    }
    /// The page with all keyboards, from the first page of Settings on.
    func keyboards() -> Bool {
        settings.terminate(); settings.launch(); rest(3)
        // Settings can come back to the page it was on.
        if find(["Add New Keyboard"]) != nil { return true }
        guard go(["General"]) else { return false }
        for _ in 0..<3 where find(["Keyboards"]) == nil { go(["Keyboard"]) }
        return go(["Keyboards"], scrolls: 0)
    }
    /// The keyboards that a language's page offers.
    func offered() -> [Thing] { things(settings).filter { $0.type == .cell && $0.frame.midY > 135 && !$0.label.isEmpty && !$0.label.hasPrefix("Add ") } }
    /// The button at the top right that adds what is chosen.
    func done() -> Thing? { things(settings).first { $0.type == .button && $0.frame.midY < 135 && $0.frame.midX > settings.frame.width / 2 && ["Done", "Add", "Confirm"].contains($0.label) } }
    func testAdd() {
        continueAfterFailure = true
        // Each as "language|its other names>keyboard|its other names>another keyboard".
        for wanted in (env["ADD"] ?? "").split(separator: ";").map(String.init) {
            let parts = wanted.split(separator: ">").map { $0.split(separator: "|").map(String.init) }
            note("  adds \(wanted)")
            guard keyboards(), go(["Add New Keyboard", "Add New Keyboard...", "Add New Keyboard…"]) else { continue }
            rest(1)
            if !go(parts[0], scrolls: 40) {
                note("  once more")
                guard keyboards(), go(["Add New Keyboard", "Add New Keyboard...", "Add New Keyboard…"]) else { continue }
                rest(2)
                guard go(parts[0], scrolls: 40) else { continue }
            }
            rest(1.5); shot("chosen"); note("  the page: \(labels())")
            // iOS 27 offers to type in it on the English keyboard first.
            if find(["Add to English"]) != nil { go(["Add New Keyboard"], scrolls: 0); note("  the page: \(labels())") }
            // The only keyboard of a language is added at once, and the page with all of them is back.
            guard done() != nil else { note("  no button to press"); shot("added"); continue }
            for keyboard in parts.dropFirst() {
                guard let row = find(keyboard) else { note("  NO \(keyboard)"); continue }
                if !row.selected { note("  chooses \"\(row.label)\""); tap(row.middle); rest(1) }
            }
            if !offered().contains(where: \.selected), let row = offered().first { note("  chooses \"\(row.label)\", the first one"); tap(row.middle); rest(1) }
            shot("marked")
            if let done = done() { note("  presses \"\(done.label)\""); tap(done.middle); rest(2) }
            shot("added")
        }
        if keyboards() { note("  the keyboards: \(labels())"); shot("all") }
        settings.terminate()
    }
}
