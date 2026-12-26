// What a tap, a held finger and a drag do to the cursor, the selection and the menu: in our text fields with
// WHO=ours, else in Apple's own.
import XCTest

final class MenuTests: XCTestCase {
    let out = ProcessInfo.processInfo.environment["OUT"]!
    let ours = ProcessInfo.processInfo.environment["WHO"] == "ours"
    lazy var app = ours ? XCUIApplication(bundleIdentifier: "test.typing") : XCUIApplication()
    var picture = 0, launched = Date()
    typealias Step = [Any]

    func note(_ s: String) { append(s, to: out) }
    func start(_ what: String, paste: Bool = true, rich: Bool = false, text: String? = nil, also: [String: String] = [:]) {
        continueAfterFailure = true
        app.launchEnvironment = ["OUT": out, "PASTE": paste ? "1" : "0", "KIND": "slint", "PAGE": "menu"]
        if let text { app.launchEnvironment["TEXT"] = text }
        for name in ["EDITS", "BEFORE", "CHOICE", "TOLD"] { if let value = ProcessInfo.processInfo.environment[name] { app.launchEnvironment[name] = value } }
        if rich { app.launchEnvironment["RICH"] = "1" }
        for (name, value) in also { app.launchEnvironment[name] = value }
        try? FileManager.default.removeItem(atPath: out + "/ready.txt")
        for f in ["line", "secret", "area", "long", "empty", "shown"] { try? FileManager.default.removeItem(atPath: out + "/places-\(f).txt") }
        note("\n===== \(what)"); launched = Date(); app.launch(); rest(1.5)
        let begun = Date()
        while !FileManager.default.fileExists(atPath: out + (ours ? "/ready.txt" : "/places-shown.txt")) && Date().timeIntervalSince(begun) < 90 { rest(0.2) }
        note("--- it begins")
    }
    func rest(_ s: TimeInterval) { Thread.sleep(forTimeInterval: s) }
    func places(_ field: String) -> [[Double]] {
        ((try? String(contentsOfFile: out + "/places-\(field).txt", encoding: .utf8)) ?? "").split(separator: "\n").map { $0.split(separator: " ").compactMap { Double($0) } }
    }
    /// The middle of a letter: 7.5 is half way between the places 7 and 8.
    func place(_ field: String, _ at: Double) -> CGPoint {
        let rows = places(field), i = Int(at)
        guard i < rows.count, rows[i].count == 2 else { return CGPoint(x: 200, y: 470) }
        let next = i + 1 < rows.count && rows[i + 1][1] == rows[i][1] ? rows[i + 1] : [rows[i][0] + 8, rows[i][1]]
        return CGPoint(x: rows[i][0] + (next[0] - rows[i][0]) * (at - Double(i)), y: rows[i][1])
    }
    /// What fingers do one after the other: when each comes down, where, what it does, and when it lifts.
    func press(_ at: Double, _ p: CGPoint, _ held: Double = 0.06) -> [Step] { [["down", at, p.x, p.y], ["up", at + held]] }
    func drag(_ at: Double, _ from: CGPoint, holds: Double, to: CGPoint, takes: Double, rests: Double = 0.3) -> [Step] {
        var steps: [Step] = [["down", at, from.x, from.y]]
        let count = max(2, Int(takes * 60))
        for i in 1...count {
            let part = Double(i) / Double(count)
            let x = Double(from.x) + Double(to.x - from.x) * part, y = Double(from.y) + Double(to.y - from.y) * part
            steps.append(["move", at + holds + takes * part, x, y])
        }
        return steps + [["up", at + holds + takes + rests]]
    }
    /// One thing the fingers do, and what shows after it.
    func step(_ what: String, wait: TimeInterval = 1.5, _ steps: [Step]) {
        note("--- \(name.contains("Film") ? String(format: "%.1f s: ", Date().timeIntervalSince(launched)) : "")\(what)")
        do { try send(steps) } catch { note("    NO: \(error)") }
        show(wait)
    }
    func send(_ steps: [Step]) throws {
        var problem: NSError?
        if !fingers(steps, &problem) { throw problem ?? NSError(domain: "fingers", code: 1) }
    }
    /// By the keyboard's own key.
    func type(_ letter: String) {
        let board = things(app).filter { $0.within.contains("keyboard") }
        // The space bar can have another name: it is the widest key.
        let widest = letter == "space" ? board.filter { $0.frame.height > 30 && $0.frame.height < 70 && $0.frame.width < 300 }.max { $0.frame.width < $1.frame.width } : nil
        guard let key = board.first(where: { $0.label.lowercased() == letter || $0.id.lowercased() == letter }) ?? widest else { return note("    NO key \(letter) among \(board.count): \(board.map(\.label).joined(separator: " "))") }
        if key.label.lowercased() != letter { note("    \(letter) is called \"\(key.label)\" \(key.id) \(key.type.rawValue), at \(Int(key.frame.minX)),\(Int(key.frame.minY)) \(Int(key.frame.width))x\(Int(key.frame.height))") }
        try? send(press(0, key.middle))
    }
    func show(_ wait: TimeInterval) {
        rest(wait); picture += 1
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: out + "/\(name.filter(\.isLetter))-\(String(format: "%02d", picture)).png"))
        let items = app.menuItems.allElementsBoundByIndex.map { "\($0.label) at \(Int($0.frame.minX)),\(Int($0.frame.minY)) \(Int($0.frame.width))x\(Int($0.frame.height))" }
        note("    on the screen: \(items.isEmpty ? "no menu" : items.joined(separator: " | "))")
    }

    func testEmpty() {
        start("an empty field")
        let p = CGPoint(x: 120, y: 88)
        step("a tap brings the cursor", wait: 2.5, press(0, p))
        step("a second tap at the same place", press(0, p))
        step("a third one", press(0, p))
        step("a finger held for 1 s", press(0, p, 1.0))
    }
    func testEmptyNothingToPaste() {
        start("an empty field, with nothing to paste", paste: false)
        let p = CGPoint(x: 120, y: 88)
        step("a tap brings the cursor", wait: 2.5, press(0, p))
        step("a second tap at the same place", press(0, p))
        step("a finger held for 1 s", press(0, p, 1.0))
        step("a tap into a line with text", press(0, place("line", 7.6)))
        step("a second one there", press(0, place("line", 7.6)))
    }
    func testTaps() {
        start("taps in a line, \"alpha beta gamma delta\"")
        step("a tap at 7.4, in beta", wait: 2.5, press(0, place("line", 7.4)))
        step("a second one there", press(0, place("line", 7.4)))
        step("a third one", press(0, place("line", 7.4)))
        step("a tap at 12.4, in the first half of gamma", press(0, place("line", 12.4)))
        step("a tap at 14.4, in its second half", press(0, place("line", 14.4)))
        step("a tap at 14.4 again", press(0, place("line", 14.4)))
        step("a tap at 13.8, another letter of the same word", press(0, place("line", 13.8)))
        step("a tap behind the text", press(0, CGPoint(x: 340, y: 132)))
        step("a second one there", press(0, CGPoint(x: 340, y: 132)))
        note("--- a letter is typed"); type("x"); show(1.0)
        step("a tap at 7.4", press(0, place("line", 7.4)))
        step("two taps with 0.30 s between", press(0, place("line", 7.4)) + press(0.36, place("line", 7.4)))
        step("a tap at 20.4", press(0, place("line", 20.4)))
        step("two taps with 0.45 s between", press(0, place("line", 7.4)) + press(0.51, place("line", 7.4)))
        step("a tap at 20.4", press(0, place("line", 20.4)))
        step("two taps with 0.60 s between", press(0, place("line", 7.4)) + press(0.66, place("line", 7.4)))
    }
    func testWords() {
        start("a word selected by two taps")
        step("a tap at 20.4, in delta", wait: 2.5, press(0, place("line", 20.4)))
        step("two quick taps at 7.4, on beta", press(0, place("line", 7.4)) + press(0.2, place("line", 7.4)))
        step("a tap on the selection", press(0, place("line", 7.4)))
        step("a second one", press(0, place("line", 7.4)))
        step("a tap beside it, at 13.4", press(0, place("line", 13.4)))
        step("two quick taps on beta", press(0, place("line", 7.4)) + press(0.2, place("line", 7.4)))
        step("a third tap on it right away", press(0, place("line", 20.4)) + press(1.0, place("line", 7.4)) + press(1.2, place("line", 7.4)) + press(1.4, place("line", 7.4)))
        step("a tap at 2.4", press(0, place("line", 2.4)))
        step("two taps, the second one held for 0.8 s", press(0, place("line", 7.4)) + press(0.2, place("line", 7.4), 0.8))
        step("a tap at 2.4", press(0, place("line", 2.4)))
        step("two taps, the second one goes on to 18.4", wait: 1.5, press(0, place("line", 7.4)) + drag(0.2, place("line", 7.4), holds: 0.1, to: place("line", 18.4), takes: 0.6))
        step("its end is dragged back to 13.4", drag(0, CGPoint(x: place("line", 22).x, y: place("line", 22).y + 12), holds: 0.15, to: place("line", 13.4), takes: 0.6))
        note("--- a letter is typed over it"); type("x"); show(1.0)
    }
    func testHolds() {
        start("a held finger")
        step("a tap at 20.4, in delta", wait: 2.5, press(0, place("line", 20.4)))
        for held in [0.2, 0.35, 0.45, 0.55, 0.8, 1.5] {
            step("held for \(held) s at 7.4", press(0, place("line", 7.4), held))
            step("a tap at 20.4", press(0, place("line", 20.4)))
        }
        step("held for 0.8 s at 7.4, then on to 13.4", drag(0, place("line", 7.4), holds: 0.8, to: place("line", 13.4), takes: 0.6))
        step("a tap at 20.4", press(0, place("line", 20.4)))
        step("held for 0.2 s at 7.4, then on to 13.4", drag(0, place("line", 7.4), holds: 0.2, to: place("line", 13.4), takes: 0.6))
        step("a tap at 20.4", press(0, place("line", 20.4)))
        step("a quick drag from 7.4 to 13.4", drag(0, place("line", 7.4), holds: 0.02, to: place("line", 13.4), takes: 0.25, rests: 0))
        step("two quick taps on beta", press(0, place("line", 7.4)) + press(0.2, place("line", 7.4)))
        step("held for 0.8 s on the selection", press(0, place("line", 7.4), 0.8))
        step("held for 0.8 s beside the selection", press(0, place("line", 14.4), 0.8))
        step("held for 0.8 s exactly where the cursor is now", press(0, place("line", 14.4), 0.8))
        step("and once more", press(0, place("line", 14.4), 0.8))
        step("a tap at 14.4", press(0, place("line", 14.4)))
        step("held for 0.8 s where the cursor is, with the menu open or not", press(0, place("line", 16), 0.8))
    }
    func testHoldWithoutCursor() {
        start("a finger held in a field that hasn't the cursor yet")
        step("held for 0.8 s at 7.4", wait: 2.5, press(0, place("line", 7.4), 0.8))
        step("held for 0.8 s in the text of several lines", wait: 2.5, press(0, place("area", 16.4), 0.8))
        step("two quick taps in the line", wait: 2.5, press(0, place("line", 7.4)) + press(0.2, place("line", 7.4)))
    }
    func testArea() {
        start("a text of several lines")
        step("a tap at 19.4, in five", wait: 2.5, press(0, place("area", 19.4)))
        step("a second one there", press(0, place("area", 19.4)))
        step("two quick taps there", press(0, place("area", 19.4)) + press(0.2, place("area", 19.4)))
        step("three quick taps there", press(0, place("area", 19.4)) + press(0.2, place("area", 19.4)) + press(0.4, place("area", 19.4)))
        step("a tap behind the second line", press(0, CGPoint(x: 330, y: place("area", 19.4).y)))
        step("a second one there", press(0, CGPoint(x: 330, y: place("area", 19.4).y)))
        step("held for 0.8 s at 2.4, then down to 34.4", drag(0, place("area", 2.4), holds: 0.8, to: place("area", 34.4), takes: 0.6))
        step("two taps at 2.4, the second goes down to 34.4", press(0, place("area", 2.4)) + drag(0.2, place("area", 2.4), holds: 0.1, to: place("area", 34.4), takes: 0.6))
    }
    func testLong() {
        start("a text that scrolls")
        step("a tap in the second line", wait: 2.5, press(0, place("long", 24.4)))
        step("a second one there", press(0, place("long", 24.4)))
        step("the text is scrolled by 20", drag(0, CGPoint(x: 250, y: 380), holds: 0.02, to: CGPoint(x: 250, y: 360), takes: 0.4))
        step("two quick taps on a word", press(0, CGPoint(x: 90, y: 340)) + press(0.2, CGPoint(x: 90, y: 340)))
        step("the text is scrolled by 20, and the finger stays for 1 s", drag(0, CGPoint(x: 250, y: 380), holds: 0.02, to: CGPoint(x: 250, y: 360), takes: 0.4, rests: 1.0))
        step("the text is flung away", wait: 3, drag(0, CGPoint(x: 250, y: 395), holds: 0.02, to: CGPoint(x: 250, y: 305), takes: 0.12, rests: 0))
        step("and back", wait: 3, drag(0, CGPoint(x: 250, y: 305), holds: 0.02, to: CGPoint(x: 250, y: 398), takes: 0.12, rests: 0))
        step("and once more", wait: 3, drag(0, CGPoint(x: 250, y: 305), holds: 0.02, to: CGPoint(x: 250, y: 398), takes: 0.12, rests: 0))
    }
    func testSecret() {
        start("a password")
        let p = place("secret", 2.4)
        step("a tap", wait: 2.5, press(0, p))
        step("a second one", press(0, p))
        step("two quick taps", press(0, p) + press(0.2, p))
        step("held for 0.8 s", press(0, p, 0.8))
    }
    /// What the handles of a word selected by two taps do. Each drag begins with that word.
    func testHandles() {
        start("the handles of a selection")
        let end = CGPoint(x: place("line", 10).x, y: place("line", 10).y + 13), begin = CGPoint(x: place("line", 6).x, y: place("line", 6).y - 13)
        func beta() {
            step("a tap at 20.4", press(0, place("line", 20.4)))
            step("two quick taps on beta", press(0, place("line", 7.4)) + press(0.2, place("line", 7.4)))
        }
        beta()
        step("a tap on the end's handle", press(0, end))
        beta()
        step("a tap on the start's handle", press(0, begin))
        beta()
        step("the end's handle held for 1 s", press(0, end, 1.0))
        beta()
        step("the end's handle goes on to 18", drag(0, end, holds: 0.15, to: CGPoint(x: place("line", 18).x, y: end.y), takes: 0.8))
        beta()
        step("the start's handle goes back to 1", drag(0, begin, holds: 0.15, to: CGPoint(x: place("line", 1).x, y: begin.y), takes: 0.8))
        beta()
        step("the end's handle goes past the start, to 1", drag(0, end, holds: 0.15, to: CGPoint(x: place("line", 1).x, y: end.y), takes: 1.2))
        beta()
        step("the start's handle goes past the end, to 18", drag(0, begin, holds: 0.15, to: CGPoint(x: place("line", 18).x, y: begin.y), takes: 1.2))
        beta()
        step("the end's handle goes below the field", drag(0, end, holds: 0.15, to: CGPoint(x: place("line", 14).x, y: end.y + 60), takes: 0.8))
        func six() {
            step("a tap at 2.4 of the text", press(0, place("area", 2.4)))
            step("two quick taps on six", press(0, place("area", 25.4)) + press(0.2, place("area", 25.4)))
        }
        let after = CGPoint(x: place("area", 27).x, y: place("area", 27).y + 13), before = CGPoint(x: place("area", 24).x, y: place("area", 24).y - 13)
        six()
        step("its end goes down a line", drag(0, after, holds: 0.15, to: CGPoint(x: place("area", 39).x, y: place("area", 39).y + 13), takes: 0.8))
        six()
        step("its start goes up a line", drag(0, before, holds: 0.15, to: CGPoint(x: place("area", 5).x, y: place("area", 5).y - 13), takes: 0.8))
        six()
        step("its end goes up past the start", drag(0, after, holds: 0.15, to: CGPoint(x: place("area", 5).x, y: place("area", 5).y + 13), takes: 1.0))
    }
    /// The menu where formatted text can be pasted, in a text that keeps the formatting and in one that doesn't.
    func testRich() {
        start("formatted text to paste", rich: true)
        step("a tap in the text", wait: 2.5, press(0, place("area", 19.4)))
        step("a second one there", press(0, place("area", 19.4)))
        choose("Paste and Match Style")
        step("two quick taps there", press(0, place("area", 4.4)) + press(0.2, place("area", 4.4)))
        step("a tap in the line, which takes only letters", wait: 2.5, press(0, place("line", 7.4)))
        step("a second one there", press(0, place("line", 7.4)))
    }
    /// A menu that is longer than the screen ends in a button, which opens all of it as a list.
    func testLongMenu() {
        start("a menu longer than the screen", rich: true)
        let word = place("area", 4.4), other = place("line", 7.4)
        let two = press(0, word) + press(0.2, word)
        step("two quick taps on a word", wait: 2, two)
        more()
        choose("Paste and Match Style")
        step("two quick taps on a word", wait: 2, two)
        more()
        step("a tap beside the list", press(0, CGPoint(x: 200, y: 480)))
        step("a tap in the text", wait: 2, press(0, word))
        step("two quick taps on a word", wait: 2, two)
        // The field loses the cursor while the list opens.
        more(press(0.1, other))
        step("a tap in the other field", wait: 2, press(0, other))
        note("    the app is \(app.state == .runningForeground ? "there" : "GONE")")
    }
    /// Where the menu lands for a selection of more than one line, with other targets and starting points for it.
    func testPlaces() {
        for (point, rect) in [("", ""), ("zero", ""), ("origin", ""), ("above", ""), ("below", ""), ("", "inset"), ("", "more"), ("", "middle"), ("", "left"), ("", "line"), ("zero", "line")] {
            start("the menu at two lines, from \(point.isEmpty ? "the middle" : point) of \(rect.isEmpty ? "all" : rect)", also: ["POINT": point, "RECT": rect])
            let from = place("area", 2.4), to = place("area", 34.4)
            step("two taps, the second goes down", press(0, from) + drag(0.2, from, holds: 0.1, to: to, takes: 0.6))
            step("a tap on the page beside the field", press(0, CGPoint(x: 200, y: 480)))
        }
        start("the menu at everything")
        step("a tap", wait: 2, press(0, place("area", 2.4))); step("a second one there", press(0, place("area", 2.4)))
        choose("Select All")
    }
    /// The parts of a menu that no name leads to, and what else is on its height.
    func row(_ of: CGRect, _ height: CGFloat) {
        for t in things(app) where t.frame.height < 100 && t.frame.width < 330 && abs(t.frame.midY - of.midY) < height && !t.within.contains("keyboard") {
            note("      \(t.type.rawValue) \"\(t.label)\" \(t.id) at \(Int(t.frame.minX)),\(Int(t.frame.minY)) \(Int(t.frame.width))x\(Int(t.frame.height))")
        }
    }
    func more(_ meanwhile: [Step] = []) {
        guard let last = app.menuItems.allElementsBoundByIndex.map({ $0.frame }).max(by: { $0.maxX < $1.maxX }) else { return note("    NO menu") }
        row(last, 6)
        let arrow = things(app).first { ["Forward", "Next Page", "Next"].contains($0.label) && abs($0.frame.midY - last.midY) < 12 }
        note("--- the button at the menu's end\(arrow.map { ", \"\($0.label)\"" } ?? "")\(meanwhile.isEmpty ? "" : ", and a finger in the other field")")
        try? send(press(0, arrow?.middle ?? CGPoint(x: last.maxX + 18, y: last.midY)) + meanwhile)
        show(1.5); row(last, 260)
    }
    /// One thing the fingers do, without a look at the screen: the log says what comes of it.
    func quick(_ what: String, wait: TimeInterval = 0.75, _ steps: [Step]) {
        note("--- \(what)")
        do { try send(steps) } catch { note("    NO: \(error)") }
        // A slow simulator hands the fingers on late.
        let lifts = steps.filter { $0[0] as? String == "up" }.count, begun = Date()
        while Date().timeIntervalSince(begun) < 15 {
            let log = (try? String(contentsOfFile: out + "/log.txt", encoding: .utf8)) ?? ""
            if (log.components(separatedBy: "\n--- ").last ?? "").components(separatedBy: "a finger lifts").count > lifts { break }
            rest(0.1)
        }
        rest(wait)
    }
    /// A tap that brings the cursor into a field. A busy Mac can take a while to get to it.
    func enter(_ field: String, _ p: CGPoint) {
        quick("\(field), a tap brings the cursor", wait: 0.5, press(0, p, 0.03))
        for _ in 0..<120 {
            let log = (try? String(contentsOfFile: out + "/log.txt", encoding: .utf8)) ?? ""
            if log.components(separatedBy: "--- it begins").last!.contains("\(field): has the cursor") { break }
            rest(0.5)
        }
        rest(2)
    }
    /// A point between two places of a text, which needn't be one after the other: an emoji has more than one.
    func between(_ field: String, _ from: Int, _ to: Int, _ part: Double) -> CGPoint {
        let a = place(field, Double(from)), b = place(field, Double(to))
        let left = Double(a.x), right = b.y == a.y ? Double(b.x) : left + 8
        return CGPoint(x: left + (right - left) * part, y: Double(a.y))
    }
    /// Where a tap puts the cursor, for each half of each letter. The cursor is in another word before each.
    func testSweepLine() {
        start("a tap on each half of each letter of a line")
        quick("line, a tap brings the cursor", wait: 2.5, press(0, place("line", 20.4)))
        for n in 0..<22 {
            for part in [0.25, 0.75] {
                quick("away", press(0, place("line", n < 11 ? 20.4 : 2.4)))
                quick("line \(Double(n) + part)", press(0, place("line", Double(n) + part)))
            }
        }
    }
    static let mixed = "Hi, it's 3.14 (or-so) a@b.co/x\n你好世界 안녕 세계 カタカナと漢字\nx 👍🏽👨‍👩‍👧 שלום incomprehensibilities"
    func testSweepMixed() {
        let text = MenuTests.mixed
        start("a tap on each half of each letter of a mixed text", text: text)
        let first = place("area", 30), last = place("area", Double(text.utf16.count))
        quick("area, a tap brings the cursor", wait: 2.5, press(0, CGPoint(x: last.x + 12, y: last.y)))
        var at = 0
        for letter in text {
            let next = at + letter.utf16.count
            defer { at = next }
            if letter == "\n" { continue }
            for part in [0.25, 0.75] {
                let p = between("area", at, next, part), far = abs(p.y - last.y) < 4 ? first : last
                quick("away", press(0, CGPoint(x: far.x + 12, y: far.y)))
                quick("area \(at)+\(part) \(letter)", press(0, p))
            }
        }
        // The cursor is in the same long word, but far from the finger.
        let word = text.utf16.count - 21, end = text.utf16.count
        quick("held at the start of the long word", press(0, place("area", Double(word)), 0.8))
        quick("a tap at its end", wait: 1.2, press(0, between("area", end - 2, end - 1, 0.5)))
        quick("held at the end of the long word", press(0, place("area", Double(end)), 0.8))
        quick("a tap at its start", wait: 1.2, press(0, between("area", word + 1, word + 2, 0.5)))
        quick("held in the middle of the long word", press(0, place("area", Double(word + 10)), 0.8))
        quick("a tap near its start", wait: 1.2, press(0, between("area", word + 2, word + 3, 0.5)))
    }
    /// A tap in or beside the word that has the cursor: whether that moves, and whether the menu comes.
    func testNear() {
        start("a tap near the cursor")
        quick("line, a tap brings the cursor", wait: 2.5, press(0, place("line", 20.4)))
        let pairs: [(Int, Double)] = [(6, 4.4), (5, 6.25), (5, 7.4), (10, 7.4), (10, 8.6), (10, 11.3), (11, 9.4), (8, 6.3), (8, 7.4), (8, 9.7), (6, 9.6), (11, 15.6), (16, 11.3), (16, 12.4), (12, 15.4), (13, 10.7), (13, 16.3), (22, 17.3), (0, 4.6)]
        for (cursor, tap) in pairs {
            quick("held at \(cursor)", press(0, place("line", Double(cursor)), 0.8))
            quick("then a tap at \(tap)", wait: 1.2, press(0, place("line", tap)))
        }
    }
    /// A tap at the edges of a selected word, and one beside it.
    func testSelected() {
        start("a tap at a selection")
        quick("line, a tap brings the cursor", wait: 2.5, press(0, place("line", 20.4)))
        for tap in [4.4, 5.25, 5.75, 6.25, 6.75, 8.4, 9.25, 9.75, 10.25, 10.75, 11.25, 12.4] {
            quick("away", press(0, place("line", 20.4)))
            quick("beta is selected", wait: 1.2, press(0, place("line", 8.4)) + press(0.2, place("line", 8.4)))
            quick("then a tap at \(tap)", wait: 1.2, press(0, place("line", tap)))
        }
    }
    func testSecretTaps() {
        start("taps in a password")
        for tap in [0.3, 1.4, 2.4, 2.6, 3.4, 3.6, 4.4, 5.4, 5.8] {
            quick("away", wait: 1.2, press(0, place("line", 20.4)))
            quick("a tap at \(tap) brings the cursor", wait: 1.5, press(0, place("secret", tap)))
        }
        quick("held at 0", press(0, place("secret", 0), 0.8))
        quick("then a tap at 5.4", wait: 1.2, press(0, place("secret", 5.4)))
        quick("held at 6", press(0, place("secret", 6), 0.8))
        quick("then a tap at 1.4", wait: 1.2, press(0, place("secret", 1.4)))
        quick("held at 3", press(0, place("secret", 3), 0.8))
        quick("then a tap at 1.4", wait: 1.2, press(0, place("secret", 1.4)))
        quick("held at 3", press(0, place("secret", 3), 0.8))
        quick("then a tap at 5.4", wait: 1.2, press(0, place("secret", 5.4)))
    }
    /// A finger that goes straight down in steps of 10 points: which line it means. A line is about 20 high.
    func testDown() {
        start("a finger that goes down over the lines")
        func down(_ first: Double, _ from: CGPoint, before: [Step] = []) -> [Step] {
            var steps: [Step] = before + [["down", first, from.x, from.y]], at = first + 0.9
            for y in stride(from: 10.0, through: 70.0, by: 10.0) { steps.append(["move", at, Double(from.x), Double(from.y) + y]); at += 0.4 }
            for y in stride(from: 60.0, through: -30.0, by: -10.0) { steps.append(["move", at, Double(from.x), Double(from.y) + y]); at += 0.4 }
            return steps + [["up", at]]
        }
        let p = place("area", 8.4)
        quick("area, a tap brings the cursor", wait: 2.5, press(0, place("area", 2.4)))
        quick("held at 8.4 for 0.9 s, then 0.4 s at each 10 points down to 70, and up to -30", wait: 1.5, down(0, p))
        quick("a tap at 2.4", press(0, place("area", 2.4)))
        quick("the second tap held at 8.4, then the same way", wait: 1.5, down(0.2, p, before: press(0, p)))
        quick("a tap at 2.4", press(0, place("area", 2.4)))
        quick("two is selected", wait: 1.2, press(0, place("area", 5.4)) + press(0.2, place("area", 5.4)))
        quick("its end's handle goes the same way", wait: 1.5, down(0, CGPoint(x: place("area", 7).x, y: place("area", 7).y + 13)))
        quick("a tap at 2.4", press(0, place("area", 2.4)))
        quick("eight is selected", wait: 1.2, press(0, place("area", 36.4)) + press(0.2, place("area", 36.4)))
        let top = CGPoint(x: place("area", 34).x, y: place("area", 34).y - 13)
        var up: [Step] = [["down", 0.0, top.x, top.y]], at = 0.9
        for y in stride(from: 10.0, through: 70.0, by: 10.0) { up.append(["move", at, Double(top.x), Double(top.y) - y]); at += 0.4 }
        quick("its start's handle goes up in the same steps", wait: 1.5, up + [["up", at]])
    }
    /// Where a tap puts the cursor at signs, at several spaces, and at the end of a line or of its wrap.
    func testSigns() {
        var text = ""
        func sweep(_ all: [Int], away: CGPoint) {
            let letters = Array(text.utf16)
            for n in all {
                for part in [0.25, 0.75] {
                    quick("away", press(0, away, 0.03))
                    quick("area \(n)+\(part) \(n < letters.count ? String(utf16CodeUnits: [letters[n]], count: 1) : "")", press(0, place("area", Double(n) + part), 0.03))
                }
            }
        }
        func tap(_ what: String, _ p: CGPoint, away: CGPoint) {
            quick("away", press(0, away, 0.03)); quick(what, press(0, p, 0.03))
        }
        text = "Is it one, two or three.\n- four  five (six)\n\"Seven\" ... eight -- nine?!"
        start("a tap at signs and at the ends of lines", text: text)
        let low = CGPoint(x: 330, y: place("area", 71).y), high = CGPoint(x: 330, y: place("area", 1).y), middle = CGPoint(x: 330, y: place("area", 30).y)
        enter("area", low)
        sweep([8, 9, 10, 13, 17] + Array(18...23), away: low)
        tap("area, behind the first line", high, away: low)
        sweep(Array(25...42), away: low)
        tap("area, behind the second line", middle, away: low)
        sweep([44, 45] + Array(49...56) + Array(60...70), away: high)
        tap("area, behind the third line", low, away: high)

        text = "This line is longer than the field is wide, so that it goes on in the next one. And on."
        start("a tap where a line wraps", text: text)
        let rows = places("area"), wrap = rows.firstIndex { $0[1] > rows[0][1] + 8 } ?? 40
        let end = CGPoint(x: 330, y: place("area", Double(text.count)).y)
        enter("area", end)
        note("    the second row begins at \(wrap)")
        sweep(Array((wrap - 7)...(wrap + 6)), away: end)
        tap("area, behind the first row", CGPoint(x: min(368, place("area", Double(wrap - 1)).x + 16), y: place("area", 1).y), away: end)
        tap("area, before the second row", CGPoint(x: 23, y: end.y), away: end)

        text = "one two  \n\n  three four"
        start("a tap at spaces around a line", text: text)
        let last = CGPoint(x: 330, y: place("area", Double(text.count)).y)
        enter("area", last)
        sweep([6, 7, 8, 11, 12, 13], away: last)
        tap("area, behind the first line", CGPoint(x: 330, y: place("area", 1).y), away: last)
        tap("area, in the empty line", CGPoint(x: 120, y: place("area", 10).y), away: last)
        tap("area, before the third line", CGPoint(x: 23, y: last.y), away: last)
    }
    /// How near the cursor a finger takes it along, after what time, and what comes of that.
    func testReach() {
        start("a finger near the cursor")
        let line = place("line", 11), far = place("line", 20.4)
        func at11(_ what: String, _ steps: [Step], wait: TimeInterval = 1) {
            quick("away", press(0, far, 0.03)); quick("the cursor goes to 11", press(0, place("line", 11.1), 0.03))
            quick("line, \(what)", wait: wait, steps)
        }
        func beside(_ x: Double, _ y: Double = 0) -> CGPoint { CGPoint(x: line.x + x, y: line.y + y) }
        enter("line", far)
        for way in [20.0, 30, 34, 36, 38, 40, 42, 44, 46, 48, 52, 60] {
            for x in [-way, way] { at11("a finger stays for 0.2 s, \(x) beside the cursor", press(0, beside(x), 0.2)) }
        }
        for held in [0.03, 0.05, 0.07, 0.09, 0.11, 0.14] {
            for _ in 0..<2 { at11("a finger stays for \(held) s, 12 beside the cursor", press(0, beside(12), held)) }
        }
        for way in [2.0, 4, 6, 8, 10, 14, 20, 40] {
            at11("a finger stays for 0.2 s, 12 beside the cursor, and goes on by \(way)", drag(0, beside(12), holds: 0.2, to: beside(12 + way), takes: 0.1, rests: 0.2))
        }
        let quickly: [(Double, Double)] = [(0.02, 10), (0.02, 20), (0.02, 40), (0.05, 40), (0.02, -40)]
        for (holds, way) in quickly {
            at11("a finger goes by \(way) after \(holds) s, from the cursor", drag(0, beside(4), holds: holds, to: beside(4 + way), takes: 0.12, rests: 0.2))
        }
        at11("a finger goes by 80 after 0.02 s, from 60 beside the cursor", drag(0, beside(-60), holds: 0.02, to: beside(20), takes: 0.2, rests: 0.2))
        at11("a finger goes down by 40 after 0.02 s, from the cursor", drag(0, beside(4), holds: 0.02, to: beside(4, 40), takes: 0.12, rests: 0.2))
        // With the menu open.
        for x in [12.0, 36, 52] {
            quick("held at 11, for the menu", wait: 1.2, press(0, line, 0.8))
            quick("line, a finger stays for 0.2 s, \(x) beside the cursor, with the menu", wait: 1, press(0, beside(x), 0.2))
        }
    }
    /// The same up and down, in a text that scrolls and in a password.
    func testReachDown() {
        start("a finger above or below the cursor")
        let five = place("area", 19), behind = CGPoint(x: 330, y: place("area", 40).y)
        func at19(_ x: Double, _ y: Double) {
            quick("away", press(0, behind, 0.03)); quick("the cursor goes to 19", press(0, place("area", 19.1), 0.03))
            quick("area, a finger stays for 0.2 s, \(x) beside and \(y) below the cursor", wait: 1, press(0, CGPoint(x: five.x + x, y: five.y + y), 0.2))
        }
        enter("area", behind)
        for y in [12.0, 16, 20, 24, 28, 32, 36] { at19(0, -y); at19(0, y) }
        let askew: [(Double, Double)] = [(24, 12), (24, 20), (24, 28), (32, 12), (32, 20), (36, 20), (40, 20), (40, 12)]
        for (x, y) in askew { at19(x, y); at19(x, -y) }
        let long = place("long", 24.1), away = CGPoint(x: 250, y: place("long", 70).y)
        enter("long", away)
        let downward: [(Double, Double)] = [(0.02, -30), (0.05, -30), (0.2, -30), (0.02, 30), (0.2, 30)]
        for (holds, y) in downward {
            quick("away", press(0, away, 0.03)); quick("the cursor goes into the second line", press(0, long, 0.03))
            quick("long, a finger goes down by \(y) after \(holds) s, from the cursor", wait: 2, drag(0, CGPoint(x: long.x + 4, y: long.y), holds: holds, to: CGPoint(x: long.x + 4, y: long.y + y), takes: 0.15, rests: 0.3))
            quick("the text goes back to its top", wait: 1.5, drag(0, CGPoint(x: 250, y: 320), holds: 0.02, to: CGPoint(x: 250, y: 395), takes: 0.12, rests: 0))
        }
        enter("secret", CGPoint(x: 330, y: place("secret", 1).y))
        for at in [5.0, 3, 0] { quick("secret, a finger stays for 0.2 s at \(at), the cursor is at the end", wait: 1, press(0, place("secret", at), 0.2)) }
    }
    /// Taps on a word that the keyboard has just corrected: whether they get to the field.
    /// Where the cursor goes with a finger that took it along.
    func testCarry() {
        start("a finger takes the cursor along")
        let line = place("line", 11), far = place("line", 20.4)
        func by(_ p: CGPoint, _ x: Double, _ y: Double = 0) -> CGPoint { CGPoint(x: Double(p.x) + x, y: Double(p.y) + y) }
        func at11(_ what: String, _ steps: [Step]) {
            quick("away", press(0, far, 0.03)); quick("the cursor goes to 11", press(0, place("line", 11.1), 0.03))
            quick("line, \(what)", wait: 1, steps)
        }
        enter("line", far)
        let along: [(Double, Double)] = [(0, 5), (0, 8), (0, 12), (0, 25), (12, 10), (12, 14), (12, 20), (12, 40), (30, 20), (30, 40), (30, -30), (-30, 40), (-30, -20)]
        for (x, way) in along {
            at11("\(x) beside the cursor for 0.2 s, then on by \(way)", drag(0, by(line, x), holds: 0.2, to: by(line, x + way), takes: 0.3, rests: 0.3))
        }
        let five = place("area", 19), behind = CGPoint(x: 330, y: place("area", 40).y)
        func at19(_ what: String, _ steps: [Step]) {
            quick("away", press(0, behind, 0.03)); quick("the cursor goes to 19", press(0, place("area", 19.1), 0.03))
            quick("area, \(what)", wait: 1, steps)
        }
        enter("area", behind)
        let ways: [(Double, Double)] = [(0, 8), (0, 14), (0, 20), (0, 26), (0, 32), (0, 40), (0, -8), (0, -14), (0, -20), (0, -26), (0, -32), (0, -40), (30, 20), (30, -20)]
        for (x, y) in ways {
            at19("on the cursor for 0.2 s, then on by \(x) and down by \(y)", drag(0, five, holds: 0.2, to: by(five, x, y), takes: 0.3, rests: 0.3))
        }
        let outside: [(Double, Double)] = [(-28, 20), (-28, -20), (34, 20)]
        for (y, x) in outside {
            at19("\(y) below the cursor for 0.2 s, then on by \(x)", drag(0, by(five, 0, y), holds: 0.2, to: by(five, x, y), takes: 0.3, rests: 0.3))
        }
        let quickly: [(Double, Double)] = [(20, 0), (40, 0), (0, 20), (0, 40), (0, -20)]
        for (x, y) in quickly {
            at19("from the cursor after 0.02 s, on by \(x) and down by \(y)", drag(0, five, holds: 0.02, to: by(five, x, y), takes: 0.15, rests: 0.3))
        }
        let long = place("long", 24.1), away = CGPoint(x: 250, y: place("long", 70).y)
        enter("long", away)
        let scrolling: [(Double, Double, Double)] = [(0.02, 40, 0), (0.2, 40, 0), (0.05, 0, -30), (0.1, 0, -30), (0.2, 0, -30), (0.2, 0, -60)]
        for (holds, x, y) in scrolling {
            quick("away", press(0, away, 0.03)); quick("the cursor goes into the second line", press(0, long, 0.03))
            quick("long, from the cursor after \(holds) s, on by \(x) and down by \(y)", wait: 2, drag(0, long, holds: holds, to: by(long, x, y), takes: 0.2, rests: 0.3))
            quick("the text goes back to its top", wait: 1.5, drag(0, CGPoint(x: 250, y: 320), holds: 0.02, to: CGPoint(x: 250, y: 395), takes: 0.12, rests: 0))
        }
    }
    /// Which line the cursor or a handle is in while a finger goes slowly down and up with it. How far it had gone
    /// then follows from the time.
    func testCarryDown() {
        start("a finger goes down and up", also: ["MOVES": "1", "TALL": "1"])
        /// In the line with that number, from 1.
        func at(_ line: Int, _ letter: Double, down: Double = 0) -> CGPoint {
            let spot = place("long", Double((line - 1) * 22) + letter)
            return CGPoint(x: Double(spot.x), y: Double(spot.y) + down)
        }
        func legs(_ from: CGPoint, holds: Double, _ ways: [(x: Double, y: Double, takes: Double)]) -> [Step] {
            var steps: [Step] = [["down", 0.0, from.x, from.y]], time = holds, x = Double(from.x), y = Double(from.y)
            for way in ways {
                let count = max(1, Int(way.takes * 60))
                for i in 1...count {
                    let part = Double(i) / Double(count)
                    steps.append(["move", time + way.takes * part, x + way.x * part, y + way.y * part])
                }
                time += way.takes + 0.4; x += way.x; y += way.y
            }
            return steps + [["up", time]]
        }
        let away = at(9, 20.5)
        func there(_ way: Double, _ takes: Double) -> [(x: Double, y: Double, takes: Double)] { [(0, way, takes), (0, -way, takes)] }
        /// By 10 points at a time, with a rest after each.
        func bits(_ way: Double) -> [(x: Double, y: Double, takes: Double)] {
            (0..<18).map { i in (x: 0.0, y: (i < 9 ? way : -way) / 9, takes: 0.15) }
        }
        func cursor(_ line: Int, _ what: String, from down: Double = 0, holds: Double = 0.3, _ ways: [(x: Double, y: Double, takes: Double)]) {
            quick("away", press(0, away, 0.03)); quick("the cursor goes into line \(line)", press(0, at(line, 2.1), 0.03))
            quick("the cursor in line \(line), \(Int(down)) below it, \(what)", wait: 1.2, legs(at(line, 4, down: down), holds: holds, ways))
        }
        func handle(_ is_end: Bool, _ what: String, _ ways: [(x: Double, y: Double, takes: Double)]) {
            quick("away", press(0, away, 0.03))
            // "long" is the word from 12 to 16 of a line.
            quick("two quick taps on a word in line 4", wait: 1.2, press(0, at(4, 14.2), 0.03) + press(0.15, at(4, 14.2), 0.03))
            quick("the \(is_end ? "end" : "start")'s handle in line 4, \(what)", wait: 1.2, legs(at(4, is_end ? 16 : 12, down: is_end ? 14 : -14), holds: 0.3, ways))
        }
        enter("long", away)
        cursor(4, "down by 90 and up", there(90, 2))
        cursor(4, "down by 70 and up", from: 20, there(70, 1.6))
        cursor(4, "down by 90 and up", from: -18, there(90, 2))
        cursor(7, "up by 90 and down", there(-90, 2))
        cursor(7, "up by 90 and down", from: 20, there(-90, 2))
        cursor(4, "at once, quickly down by 90 and up", holds: 0.02, there(90, 0.5))
        cursor(7, "at once, quickly up by 90 and down", holds: 0.02, there(-90, 0.5))
        cursor(4, "bit by bit down by 90 and up", bits(90))
        cursor(7, "bit by bit up by 90 and down", bits(-90))
        handle(true, "down by 80 and up", there(80, 1.8))
        handle(true, "up by 60 and down", there(-60, 1.4))
        handle(true, "bit by bit down by 80 and up", bits(80))
        handle(false, "down by 80 and up", there(80, 1.8))
        handle(false, "up by 60 and down", there(-60, 1.4))
        handle(false, "bit by bit up by 60 and down", bits(-60))
        quick("away", press(0, away, 0.03))
        quick("held beside the cursor in line 4 for 0.8 s, down by 90 and up", wait: 1.2, legs(at(4, 14.4), holds: 0.8, there(90, 2)))
        quick("away", press(0, away, 0.03))
    }
    func testFilmNear() {
        start("a film of a finger near the cursor")
        let line = place("line", 11), beside = CGPoint(x: Double(line.x) + 12, y: Double(line.y)), farther = CGPoint(x: Double(line.x) + 30, y: Double(line.y))
        step("a tap at 20.4", wait: 1, press(0, place("line", 20.4)))
        step("a tap at 11", wait: 1.5, press(0, place("line", 11.1)))
        step("12 beside the cursor for 0.6 s, then on to 17.4", wait: 1.5, drag(0, beside, holds: 0.6, to: place("line", 17.4), takes: 1.0, rests: 0.5))
        step("a tap at 20.4", wait: 1, press(0, place("line", 20.4)))
        step("a tap at 11", wait: 1.5, press(0, place("line", 11.1)))
        step("30 beside the cursor for 0.6 s", wait: 2, press(0, farther, 0.6))
        step("on the cursor for 0.2 s", wait: 2, press(0, line, 0.2))
        step("from the cursor on to 17.4 at once", wait: 1.5, drag(0, line, holds: 0.02, to: place("line", 17.4), takes: 0.6, rests: 0.5))
        let five = place("area", 19)
        step("a tap in the second line", wait: 1.5, press(0, place("area", 19.1)))
        step("on the cursor for 0.3 s, then down by 40", wait: 1.5, drag(0, five, holds: 0.3, to: CGPoint(x: Double(five.x), y: Double(five.y) + 40), takes: 1.0, rests: 0.5))
    }
    /// For the log and a film: what is in the magnifying glass while a finger rests at the cursor, at a handle and
    /// beside both.
    func testGlassFilm() {
        start("what is in the magnifying glass", also: ["GLASS": ProcessInfo.processInfo.environment["GLASS"] ?? "look"])
        let cursor = place("area", 19)
        step("a tap in the second line", wait: 1.5, press(0, place("area", 19.1)))
        step("on the cursor for 1.2 s, then on to 24", wait: 1.5, drag(0, cursor, holds: 1.2, to: place("area", 24), takes: 0.4, rests: 0.5))
        step("two quick taps on five", wait: 1.5, press(0, place("area", 20.4)) + press(0.2, place("area", 20.4)))
        let end = place("area", 23), start = place("area", 19)
        step("the end's handle held for 1.2 s, then on to 26", wait: 1.5, drag(0, CGPoint(x: end.x, y: end.y + 13), holds: 1.2, to: CGPoint(x: place("area", 26).x, y: end.y + 13), takes: 0.4, rests: 0.5))
        step("the start's handle held for 1.2 s, then back to 15", wait: 1.5, drag(0, CGPoint(x: start.x, y: start.y - 13), holds: 1.2, to: CGPoint(x: place("area", 15).x, y: start.y - 13), takes: 0.4, rests: 0.5))
        step("a tap behind the first line", wait: 1.5, press(0, CGPoint(x: 330, y: place("area", 0).y)))
        step("held for 1.4 s in the third line", wait: 1.5, press(0, place("area", 34.5), 1.4))
    }
    /// How long the keyboard takes to hear of a change, over a thousand of them.
    func testOften() {
        start("the end's handle goes to and fro", also: ["MOVES": "1", "CHOICE": "1"])
        step("a tap at 20.4", press(0, place("line", 20.4)))
        step("two quick taps on beta", press(0, place("line", 7.4)) + press(0.2, place("line", 7.4)))
        let end = CGPoint(x: place("line", 10).x, y: place("line", 10).y + 13), far = CGPoint(x: place("line", 21).x, y: end.y)
        for n in 1...50 {
            note("--- to and fro, \(n)")
            try? send(drag(0, end, holds: 0.15, to: far, takes: 0.8, rests: 0.1) + drag(1.4, far, holds: 0.15, to: end, takes: 0.8, rests: 0.1))
            rest(0.3)
        }
        show(1)
    }
    /// A finger that comes down, rests, and then goes from place to place, with a rest at each.
    func path(_ at: Double, _ from: CGPoint, holds: Double, _ ways: [(to: CGPoint, takes: Double)]) -> [Step] {
        var steps: [Step] = [["down", at, from.x, from.y]], time = at + holds, last = from
        for way in ways {
            let count = max(1, Int(way.takes * 60))
            for i in 1...count {
                let part = Double(i) / Double(count)
                let x = Double(last.x) + Double(way.to.x - last.x) * part, y = Double(last.y) + Double(way.to.y - last.y) * part
                steps.append(["move", time + way.takes * part, x, y])
            }
            time += way.takes + 0.3; last = way.to
        }
        return steps + [["up", time]]
    }
    /// A finger takes the cursor along: from the cursor, and once it was held. What the keyboard hears of it meanwhile.
    func testAlongCursor() {
        start("a finger takes the cursor along", also: ["MOVES": "1", "CHOICE": "1"])
        let near = place("line", 20), far = place("line", 3), beside = place("line", 8.4), above = place("area", 5), below = place("area", 34)
        for n in 1...3 {
            step("a tap at 20.4, \(n)", press(0, place("line", 20.4)))
            step("from the cursor to 3 and back, \(n)", path(0, near, holds: 0.3, [(far, 1.2), (near, 1.2)]))
            step("from the cursor at once to 3, \(n)", path(0, place("line", 22), holds: 0.02, [(far, 0.6)]))
            step("held at 8.4, then to 20 and to 3, \(n)", path(0, beside, holds: 0.8, [(near, 1.0), (far, 1.0)]))
        }
        step("a tap in the first line", press(0, place("area", 5.4)))
        for n in 1...2 { step("held in the third line, then up and down, \(n)", path(0, below, holds: 0.8, [(above, 1.2), (below, 1.2)])) }
    }
    /// The second of two taps selects on as it goes, by words: how soon the selection follows it.
    func testAlong() {
        start("a second tap goes along", also: ["MOVES": "1", "CHOICE": "1"])
        let alpha = place("line", 2.4), delta = place("line", 21), second = place("long", 24.4), fourth = place("long", 76)
        for n in 1...3 {
            step("a tap at 20.4, \(n)", press(0, place("line", 20.4)))
            step("two taps on alpha, the second goes on to delta and back, \(n)", press(0, alpha) + path(0.2, alpha, holds: 0.3, [(delta, 1.2), (alpha, 1.2)]))
        }
        for n in 1...3 {
            step("a tap behind the third line, \(n)", press(0, place("long", 64)))
            step("two taps in the second line, the second goes on into the fourth and back, \(n)", press(0, second) + path(0.2, second, holds: 0.3, [(fourth, 1.2), (second, 1.2)]))
        }
    }
    func testBubble() {
        let end = CGPoint(x: 340, y: 88), word = CGPoint(x: 40, y: 88)
        func taps() {
            step("a tap on the word", press(0, word))
            step("a second tap on the word", press(0, word))
            step("two quick taps on the word", press(0, word) + press(0.2, word))
            step("a tap behind it", press(0, end))
            step("held for 0.8 s on the word", press(0, word, 0.8))
        }
        begin("corrected by a tap behind it", keys: ["t", "e", "h"])
        step("a tap where the cursor is", press(0, end)); taps()
        begin("corrected by a space", keys: ["t", "e", "h", "space"]); taps()
        begin("corrected by a space, and typed on", keys: ["t", "e", "h", "space", "a", "space"]); taps()
    }
    /// The empty field with something typed.
    func begin(_ what: String, keys: [String]) {
        start(what)
        step("a tap in the empty field", wait: 2.5, press(0, CGPoint(x: 120, y: 88)))
        note("--- typed: \(keys.joined(separator: " "))")
        for key in keys { type(key); rest(0.25) }
        show(1)
    }
    /// For a film: the magnifying glass at a held finger and at a handle, and a selection while its text scrolls.
    func testFilm() {
        start("a film")
        step("a tap at 20.4", wait: 1, press(0, place("line", 20.4)))
        step("held for 1 s at 7.4, then on to 15.4", wait: 1, drag(0, place("line", 7.4), holds: 1.0, to: place("line", 15.4), takes: 1.0, rests: 0.5))
        step("held for 1 s where the cursor is, then back to 3.4", wait: 1, drag(0, place("line", 15.4), holds: 1.0, to: place("line", 3.4), takes: 1.0, rests: 0.5))
        step("two quick taps on beta", wait: 1, press(0, place("line", 7.4)) + press(0.2, place("line", 7.4)))
        let end = CGPoint(x: place("line", 10).x, y: place("line", 10).y + 13)
        step("the end's handle held for 1 s, then on to 18", wait: 1, drag(0, end, holds: 1.0, to: CGPoint(x: place("line", 18).x, y: end.y), takes: 1.0, rests: 0.5))
        step("a tap in the second line of the long text", wait: 1, press(0, place("long", 24.4)))
        step("two quick taps there", wait: 1, press(0, place("long", 24.4)) + press(0.2, place("long", 24.4)))
        step("the text is scrolled by 15 and back", wait: 1, drag(0, CGPoint(x: 250, y: 380), holds: 0.02, to: CGPoint(x: 250, y: 365), takes: 0.5) + drag(1.2, CGPoint(x: 250, y: 365), holds: 0.02, to: CGPoint(x: 250, y: 390), takes: 0.5))
        step("the text is scrolled by 60, so that the word is gone", wait: 1, drag(0, CGPoint(x: 250, y: 390), holds: 0.02, to: CGPoint(x: 250, y: 320), takes: 0.8))
        step("and back again", wait: 1, drag(0, CGPoint(x: 250, y: 320), holds: 0.02, to: CGPoint(x: 250, y: 400), takes: 0.8))
    }
    /// A word that the keyboard would correct, and then a finger somewhere else before that is done.
    func testCommit() {
        start("a word that isn't finished")
        func teh() { for key in ["space", "t", "e", "h"] { type(key); rest(0.25) }; rest(0.8); show(0.2) }
        step("a tap behind the line", wait: 2.5, press(0, CGPoint(x: 340, y: 132)))
        note("--- teh is typed there"); teh()
        step("two quick taps on beta", press(0, place("line", 7.4)) + press(0.2, place("line", 7.4)))
        step("a tap behind the text", wait: 2.5, press(0, CGPoint(x: 340, y: place("area", 40).y)))
        note("--- teh is typed there"); teh()
        step("a tap at 21.4, in five", press(0, place("area", 21.4)))
        step("a tap behind the text", wait: 2, press(0, CGPoint(x: 340, y: place("area", 40).y)))
        note("--- teh is typed there"); teh()
        step("held for 1 s at 21.4, in five", press(0, place("area", 21.4), 1.0))
        step("a tap behind the text", wait: 2, press(0, CGPoint(x: 340, y: place("area", 40).y)))
        note("--- teh is typed there"); teh()
        step("a tap in the empty field", wait: 2.5, press(0, CGPoint(x: 120, y: 88)))
        note("--- teh is typed there"); teh()
        step("a tap where the cursor is", press(0, CGPoint(x: 340, y: 88)))
        choose("Select All")
        step("a tap behind the text", wait: 2, press(0, CGPoint(x: 340, y: 88)))
        note("--- teh is typed there"); teh()
        step("a tap where the cursor is", press(0, CGPoint(x: 340, y: 88)))
        choose("Paste")
        step("a tap on the page beside the field", press(0, CGPoint(x: 200, y: 480)))
    }
    /// The keyboard corrects a word, and then a finger wants the menu: what iOS shows for the correction, whether the
    /// menu can be used, and whether the correction can be taken back.
    func testChoice() {
        let end = CGPoint(x: 340, y: 88), word = CGPoint(x: 40, y: 88)
        // The keyboard keeps to a word that was taken back once, and both apps type with the same one.
        let (first, second) = ours ? ("adn", "wiht") : ("hte", "taht")
        func begin(_ what: String, _ keys: String...) { self.begin(what, keys: keys) }
        /// Paste from the menu, which may need one more tap.
        func paste(_ at: CGPoint) {
            if !app.menuItems["Paste"].firstMatch.exists { step("no menu yet, so one more tap there", press(0, at)) }
            choose("Paste")
        }
        begin("corrected by the tap itself", "t", "e", "h")
        step("a tap where the cursor is", press(0, end)); paste(end)
        begin("the same, and the menu a tap later", "t", "e", "h")
        step("a tap where the cursor is", press(0, end))
        step("a tap on the page beside the field", press(0, CGPoint(x: 200, y: 480)))
        step("a tap where the cursor is", press(0, end)); paste(end)
        begin("corrected by the tap, and typed on", "t", "e", "h")
        step("a tap where the cursor is", press(0, end))
        note("--- a letter is typed"); type("x"); show(1)
        begin("corrected by the first of two taps", "t", "e", "h")
        step("two quick taps on the word", press(0, word) + press(0.2, word)); paste(word)
        begin("corrected by a held finger", "t", "e", "h")
        step("held for 0.8 s where the cursor is", press(0, end, 0.8)); paste(end)
        begin("corrected by a space", "t", "e", "h", "space")
        step("a tap where the cursor is", press(0, end)); paste(end)
        begin("a tap on a corrected word", "t", "e", "h", "space", "a", "space")
        step("a tap on the word", press(0, word)); paste(word)
        begin("two taps on a corrected word", "t", "e", "h", "space", "a", "space")
        step("two quick taps on the word", press(0, word) + press(0.2, word)); paste(word)
        self.begin("a correction taken back", keys: first.map(String.init) + ["space"])
        step("a tap on the word", press(0, word))
        takeBack()
        self.begin("a correction by the tap taken back", keys: second.map(String.init))
        step("a tap where the cursor is", press(0, end))
        takeBack()
        note("--- a letter is typed"); type("x"); show(1)
    }
    /// The first of the words that iOS offers at a corrected one, which is what was typed.
    func takeBack() {
        let lines = ((try? String(contentsOfFile: out + "/log.txt", encoding: .utf8)) ?? "").split(separator: "\n")
        guard let line = lines.last(where: { $0.contains("CORRECTION'S VIEWS: ") }), let found = line.range(of: #"ChoiceAccelerationBubble -?\d+,-?\d+ \d+x\d+"#, options: .regularExpression) else { return note("--- NO words are offered") }
        let numbers = line[found].split(whereSeparator: { !"-0123456789".contains($0) }).compactMap { Double($0) }
        guard numbers.count == 4 else { return note("--- NO place in \(line[found])") }
        step("the first word that iOS offers there", press(0, CGPoint(x: numbers[0] + min(24, numbers[2] / 6), y: numbers[1] + numbers[3] / 2)))
    }
    /// The cursor goes into a word where nothing is typed, and then somewhere else: the text must stay as it is.
    func testInside() {
        start("the cursor inside a word, with nothing typed")
        step("a tap in the line", wait: 2.5, press(0, place("line", 20.4)))
        step("held at 8, in beta", press(0, place("line", 8), 0.8))
        step("a tap at 20.4", press(0, place("line", 20.4)))
        step("held at 8", press(0, place("line", 8), 0.8))
        step("held at 13, in gamma", press(0, place("line", 13), 0.8))
        step("two quick taps on alpha", press(0, place("line", 2.4)) + press(0.2, place("line", 2.4)))
        step("held at 8", press(0, place("line", 8), 0.8))
        step("a tap at 21.4 of the text", wait: 2.5, press(0, place("area", 21.4)))
        step("held at 21, in five", press(0, place("area", 21), 0.8))
        step("a tap behind the text", press(0, CGPoint(x: 340, y: place("area", 40).y)))
        step("held at 21", press(0, place("area", 21), 0.8))
        step("held at 5, in two", press(0, place("area", 5), 0.8))
        step("a tap at 5.4, in the same word", press(0, place("area", 5.4)))
        step("held at 21", press(0, place("area", 21), 0.8))
        step("a tap in the empty field", wait: 2.5, press(0, CGPoint(x: 120, y: 88)))
        // The same with a letter typed there.
        step("held at 21", wait: 2.5, press(0, place("area", 21), 0.8))
        note("--- x is typed"); type("x"); show(1.2)
        step("a tap behind the text", press(0, CGPoint(x: 340, y: place("area", 40).y)))
    }
    func testShown() {
        if ours { return }
        start("a text to be read only")
        let p = place("shown", 6.4)
        step("a tap", press(0, p))
        step("two quick taps", press(0, p) + press(0.2, p))
        step("a tap beside it", press(0, CGPoint(x: 200, y: 480)))
        step("held for 0.8 s", press(0, p, 0.8))
        step("a tap on the selection", press(0, p))
        step("a tap in the same text beside the selection", press(0, place("shown", 13.4)))
    }
    func testActions() {
        start("what is chosen in the menu")
        step("a tap at 20.4", wait: 2.5, press(0, place("line", 20.4)))
        step("a second one", press(0, place("line", 20.4)))
        choose("Select")
        choose("Copy")
        step("a tap at 2.4", press(0, place("line", 2.4)))
        step("a second one", press(0, place("line", 2.4)))
        choose("Select All")
        choose("Cut")
        step("a tap where the cursor is already", press(0, CGPoint(x: 120, y: 132)))
        choose("Paste")
        step("a tap at 2.4", press(0, place("line", 2.4)))
        step("a tap on the page beside the field", press(0, CGPoint(x: 200, y: 480)))
    }
    func choose(_ title: String) {
        note("--- \(title) is chosen")
        let entry = app.menuItems[title].firstMatch, item = entry.exists ? entry : app.buttons[title].firstMatch
        if item.exists { let f = item.frame; try? send(press(0, CGPoint(x: f.midX, y: f.midY))) } else { note("    NO \(title) there") }
        show(1.5)
        let board = XCUIApplication(bundleIdentifier: "com.apple.springboard").alerts.firstMatch
        if board.exists { note("    AN ALERT: \(board.label)"); board.buttons.element(boundBy: 0).tap(); rest(1) }
    }
}
