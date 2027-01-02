// The same keys pressed in one of Apple's text fields and in one of ours, with what each holds after every key.
import XCTest

enum Act: CustomStringConvertible {
    case key(String), field(Int), candidate(Int), hold(String, Double), slide(CGFloat, CGFloat), wait(Double), at(CGFloat, CGFloat)
    /// Two quick taps, a finger that rests, and one that comes down at the first place and goes on to the others.
    case twice(CGFloat, CGFloat), press(CGFloat, CGFloat, Double), path([(CGFloat, CGFloat)], rests: Double, takes: Double)
    var description: String {
        switch self {
        case .key(let k): return k
        case .field(let n): return "field \(n)"
        case .candidate(let n): return "candidate \(n)"
        case .hold(let k, let s): return "hold \(k) for \(s) s"
        case .slide(let x, let y): return "slide on space by \(x), \(y)"
        case .wait(let s): return "wait \(s) s"
        case .at(let x, let y): return "tap at \(Int(x)),\(Int(y))"
        case .twice(let x, let y): return "two quick taps at \(Int(x)),\(Int(y))"
        case .press(let x, let y, let s): return "\(s) s at \(Int(x)),\(Int(y))"
        case .path(let places, let rests, let takes): return "from " + places.map { "\(Int($0.0)),\(Int($0.1))" }.joined(separator: " to ") + ", resting \(rests) s, in \(takes) s each"
        }
    }
}
/// By code point: a space and the sign of a vowel behind it would be one character.
func keys(_ names: String) -> [Act] { names.unicodeScalars.split(separator: " ").map { .key(String(String.UnicodeScalarView($0))) } }

/// One element of the screen, from a single look at all of it.
struct Thing {
    let type: XCUIElement.ElementType, label: String, id: String, frame: CGRect, within: String, selected: Bool
    var middle: CGPoint { CGPoint(x: frame.midX, y: frame.midY) }
}
func things(_ app: XCUIApplication) -> [Thing] {
    guard let top = try? app.snapshot() else { return [] }
    var found: [Thing] = []
    func go(_ one: any XCUIElementSnapshot, _ within: String) {
        found.append(Thing(type: one.elementType, label: one.label, id: one.identifier, frame: one.frame, within: within, selected: one.isSelected))
        let name = one.elementType == .keyboard ? "keyboard" : one.identifier
        for child in one.children { go(child, name.isEmpty ? within : within + "/" + name) }
    }
    go(top, "")
    return found
}
func append(_ s: String, to out: String) {
    let line = s + "\n", path = out + "/log.txt"
    if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() } else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
}
func tap(_ p: CGPoint) { var e: NSError?; _ = fingers([["down", 0.0, p.x, p.y], ["up", 0.07]], &e) }

final class TypingTests: XCTestCase {
    let env = ProcessInfo.processInfo.environment
    let app = XCUIApplication(bundleIdentifier: "test.typing")
    var name_ = "", folder = "", extra: [String: String] = [:]
    /// The way to another keyboard, the first of testA0Ways that composes.
    static var way = "own"
    var out: String { env["OUT"]! }

    override func setUp() { continueAfterFailure = true }

    func note(_ s: String) { append(s, to: out) }
    func last(_ file: String) -> String {
        guard let text = try? String(contentsOfFile: folder + "/\(file).txt", encoding: .utf8) else { return "?" }
        return text.split(separator: "\n", omittingEmptySubsequences: false).dropLast().last.map(String.init) ?? "?"
    }
    /// What the text field holds, once that stays the same for a moment.
    func settled() -> String {
        var now = last("uikit"), since = Date()
        let begun = Date()
        while Date().timeIntervalSince(since) < 0.45 && Date().timeIntervalSince(begun) < 5 {
            Thread.sleep(forTimeInterval: 0.05)
            let next = last("uikit")
            if next != now { now = next; since = Date() }
        }
        return now
    }
    func shot(_ name: String) { try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: folder + "/\(name).png")) }

    let names: [String: [String]] = [
        "space": ["space", " ", "空格", "空白", "次候補", "変換", "間隔", "스페이스", "เว้นวรรค", "مسافة", "dấu cách"],
        "return": ["Return", "return", "換行", "换行", "確定", "确定", "改行", "確認", "确认", "완료", "엔터"],
        "delete": ["delete", "Delete", "删除", "刪除", "削除", "삭제", "ลบ", "حذف"],
        "more": ["more", "numbers", "123"],
    ]
    var all: [Thing] = []
    func find(_ name: String) -> Thing? {
        let board = all.filter { $0.within.contains("keyboard") && ($0.type == .key || $0.type == .button) && $0.frame.width > 4 }
        for one in names[name] ?? [name, name.uppercased(), name.lowercased()] {
            if let found = board.first(where: { $0.label == one || $0.id == one }) { return found }
        }
        return nil
    }
    /// The words over the keyboard.
    func offers() -> [String] { all.filter { $0.within.contains("SystemInputAssistantView") && !$0.label.isEmpty }.map(\.label) }
    func candidates() -> [Thing] {
        guard let top = all.first(where: { $0.type == .keyboard })?.frame.minY else { return [] }
        return all.filter { ($0.type == .cell || $0.within.contains("SystemInputAssistantView")) && !$0.label.isEmpty && $0.frame.minY > top - 70 && $0.frame.maxY < top + 70 && $0.frame.width > 4 }
    }
    func act(_ act: Act) -> String? {
        switch act {
        case .key(let name):
            guard let key = find(name) else { return "no key \(name) among \(all.filter { $0.within.contains("keyboard") }.map(\.label))" }
            tap(key.middle)
        case .field(let n):
            tap(CGPoint(x: app.frame.width - 60, y: 70 + 40 * CGFloat(n) + (n == 5 ? 80 : 17)))
            Thread.sleep(forTimeInterval: 1.2)
        case .candidate(let n):
            let there = candidates()
            guard there.count > n else { return "no candidate \(n) among \(there.map(\.label))" }
            tap(there[n].middle)
        case .hold(let name, let time):
            guard let key = find(name) else { return "no key \(name)" }
            var e: NSError?; _ = fingers([["down", 0.0, key.middle.x, key.middle.y], ["up", time]], &e); Thread.sleep(forTimeInterval: 0.3)
        case .slide(let x, let y):
            guard let key = find("space") else { return "no space" }
            var steps: [[Any]] = [["down", 0.0, key.middle.x, key.middle.y]]
            for i in 1...40 { let part = Double(i) / 40; steps.append(["move", 1.2 + part * 0.8, Double(key.middle.x) + Double(x) * part, Double(key.middle.y) + Double(y) * part]) }
            steps.append(["up", 2.4]); var e: NSError?; _ = fingers(steps, &e); Thread.sleep(forTimeInterval: 0.3)
        case .wait(let time): Thread.sleep(forTimeInterval: time)
        case .at(let x, let y): tap(CGPoint(x: x, y: y)); Thread.sleep(forTimeInterval: 1.2)
        case .twice(let x, let y):
            var e: NSError?; _ = fingers([["down", 0.0, x, y], ["up", 0.06], ["down", 0.2, x, y], ["up", 0.26]], &e); Thread.sleep(forTimeInterval: 1.2)
        case .press(let x, let y, let time):
            var e: NSError?; _ = fingers([["down", 0.0, x, y], ["up", time]], &e); Thread.sleep(forTimeInterval: 1.2)
        case .path(let places, let rests, let takes):
            var steps: [[Any]] = [["down", 0.0, places[0].0, places[0].1]], time = rests, last = places[0]
            for place in places.dropFirst() {
                let count = max(1, Int(takes * 60))
                for i in 1...count {
                    let part = Double(i) / Double(count)
                    steps.append(["move", time + takes * part, Double(last.0) + Double(place.0 - last.0) * part, Double(last.1) + Double(place.1 - last.1) * part])
                }
                time += takes + rests; last = place
            }
            steps.append(["up", time]); var e: NSError?; _ = fingers(steps, &e); Thread.sleep(forTimeInterval: 1.2)
        }
        return nil
    }

    /// Without the cursor, which our app's side doesn't say inside of a composition.
    func plain(_ s: String) -> String { s.contains("[") ? s.filter { !"|{}".contains($0) } : s }

    func run(_ kind: String, _ keyboard: String, _ field: Int, _ acts: [Act], _ round: Int) -> [String] {
        folder = out + "/\(name_)-\(kind)\(round == 0 ? "" : "-\(round + 1)")"
        try? FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o777])
        app.launchEnvironment = ["KIND": kind, "KEYBOARD": keyboard, "OUT": folder, "WAY": TypingTests.way].merging(extra) { $1 }
        app.launch()
        Thread.sleep(forTimeInterval: 2)
        _ = act(.field(field))
        if !app.keyboards.firstMatch.waitForExistence(timeout: 40) { note("NO \(name_) \(kind): no keyboard, \(settled())"); shot("none"); return [] }
        for label in ["Continue", "继续", "繼續", "続ける", "계속"] where app.buttons[label].exists { app.buttons[label].tap(); Thread.sleep(forTimeInterval: 0.6) }
        Thread.sleep(forTimeInterval: 1)
        shot("begin")
        try? app.debugDescription.write(toFile: folder + "/tree.txt", atomically: true, encoding: .utf8)
        var states = [settled()]
        for (n, one) in acts.enumerated() {
            all = things(app)
            append("before \(one): \(states.last!), offers \(offers())", to: folder)
            if let trouble = act(one) { note("NO \(name_) \(kind) step \(n + 1): \(trouble)"); shot("trouble-\(n + 1)"); states.append("-"); continue }
            states.append(settled())
            if kind != "native" {
                let ours = last("slint")
                if !ours.contains("?"), !states.last!.contains("*"), states.last! != "nothing", plain(ours) != plain(states.last!) { note("NO \(name_) step \(n + 1) \(one): the app has \"\(ours)\", UIKit \"\(states.last!)\"") }
            }
            if n % 3 == 2 || extra["MOVES"] != nil { shot("step-\(n + 1)") }
        }
        all = things(app); append("at the end: \(states.last!), offers \(offers())", to: folder)
        shot("end")
        if app.state != .runningForeground { note("NO \(name_) \(kind): the app is gone, \(app.state.rawValue)") }
        app.terminate()
        return states
    }
    func both(_ name: String, _ keyboard: String, _ field: Int, _ acts: [Act], rounds: Int = 1) {
        name_ = name
        // One of the two alone: Apple's to see what it does, or ours to be compared with an earlier log of that.
        if let only = env["ONLY"], !only.isEmpty {
            let states = run(only, keyboard, field, acts, 0)
            note("== \(name)")
            for (n, state) in states.enumerated() { note("   \(n == 0 ? "at first" : "\(acts[n - 1])"): \(state)") }
            return
        }
        for round in 0..<rounds {
            let theirs = run("native", keyboard, field, acts, round), ours = run("slint", keyboard, field, acts, round)
            note("== \(name)\(round == 0 ? "" : ", round \(round + 1)")")
            guard theirs.count == ours.count else { note("NO \(name): \(theirs.count) and \(ours.count) steps"); continue }
            var wrong = 0
            for (n, (a, b)) in zip(theirs, ours).enumerated() {
                let step = n == 0 ? "at first" : "\(acts[n - 1])"
                if a == b { note("   \(step): \(a)") } else { wrong += 1; note("NO \(step): UIKit's \"\(a)\", ours \"\(b)\"") }
            }
            let missing = theirs.filter { $0 == "-" }.count
            note(missing > 0 ? "NO \(name): \(missing) of \(theirs.count) keys weren't there" : "\(wrong == 0 ? "OK" : "NO") \(name): \(wrong) of \(theirs.count) differ")
        }
    }
    let us = "en_US@sw=QWERTY;hw=Automatic"

    /// Which way makes a keyboard compose, in UIKit's own text field: three keys that are one syllable.
    func testA0Ways() {
        var good: String?
        for way in ["own", "prepare", "set", "only"] {
            TypingTests.way = way; name_ = "ways-\(way)"
            let states = run("native", "ko_KR@sw=Korean;hw=Automatic", 5, keys("ㅎ ㅏ ㄴ"), 0)
            let modes = (try? String(contentsOfFile: folder + "/modes.txt", encoding: .utf8)) ?? ""
            note("\(way): \(states)\n" + modes.split(separator: "\n").map { "      \($0)" }.joined(separator: "\n"))
            if good == nil, states.last?.contains("한") == true { good = way }
        }
        TypingTests.way = good ?? "own"
        note("\(good == nil ? "NO way composes" : "OK ways: \(good!) composes")")
    }
    func testA1English() { both("english", us, 5, keys("t e h") + [.wait(1.5)] + keys("space d o n t") + [.wait(1.5)] + keys("space space h i return y o delete delete delete"), rounds: 2) }
    func testA2Typing() { both("typing", us, 5, keys("o n e") + [.wait(1.5)] + keys("space t w o space t h r e e") + [.hold("delete", 3), .key("a")]) }
    func testA3Cursor() { both("cursor", us, 5, keys("o n e space t w o space t h r e e") + [.slide(-60, 0), .key("x"), .slide(40, 0), .key("delete")]) }
    func testA4Signs() { both("signs", us, 5, keys("a space more - - '") + [.wait(0.5)] + keys("more \"")) }
    func testB1Fields() { both("fields", us, 0, keys("a b space c") + [.field(3)] + keys("a b space t e h space") + [.field(1)] + keys("a b delete c") + [.field(0)] + keys("d")) }
    func testB3Password() { extra = ["SECRET": "1"]; both("password", us, 1, keys("a b delete c space d")) }
    func testB2Numbers() { both("numbers", us, 2, keys("1 2 0 delete 5") + [.field(4)] + keys("- 1 . 5")) }
    func testC1Pinyin() { both("pinyin", "zh_Hans-Pinyin@sw=Pinyin-Simplified;hw=Automatic", 5, keys("n i h a o space w o delete delete w o return n i") + [.candidate(1)] + keys("m a delete space")) }
    func testC2Switch() { both("switch", "zh_Hans-Pinyin@sw=Pinyin-Simplified;hw=Automatic", 5, keys("n i h a o") + [.field(0)] + keys("w o space") + [.field(5)] + keys("m a space")) }
    func testC3Zhuyin() { both("zhuyin", "zh_Hant-Zhuyin@sw=Zhuyin;hw=Automatic", 5, keys("ㄋ ㄧ 三聲、 ㄏ ㄠ 三聲、 space delete")) }
    func testD1Kana() { both("kana", "ja_JP-Kana@sw=Kana;hw=Automatic", 5, keys("か な た") + [.candidate(0)] + keys("あ delete さ return わ delete")) }
    func testD2Romaji() { both("romaji", "ja_JP-Romaji@sw=QWERTY-Japanese;hw=Automatic", 5, keys("k y o u space return n i h o n g o") + [.candidate(0)] + keys("k a return")) }
    func testE1Korean() { both("korean", "ko_KR@sw=Korean;hw=Automatic", 5, keys("ㅎ ㅏ ㄴ ㄱ ㅡ ㄹ space ㅇ ㅓ delete delete ㅁ ㅏ ㄹ ㅏ return")) }
    func testE2Thai() { both("thai", "th_TH@sw=Thai;hw=Automatic", 5, keys("ส ว \u{0E31} ส ด \u{0E35} delete \u{0E35} space")) }
    func testE3Arabic() { both("arabic", "ar@sw=Arabic;hw=Automatic", 5, keys("س ل ا م space ا delete") + [.slide(-40, 0), .key("م")]) }
    func testE4Hebrew() { both("hebrew", "he_IL@sw=Hebrew;hw=Automatic", 5, keys("ש ל ו ם space א delete")) }
    func testE5Vietnamese() { both("vietnamese", "vi_VN@sw=QWERTY-Vietnamese;hw=Automatic", 5, keys("t i e e n g s space v i e e j t delete")) }
    func testE6Emoji() { both("emoji", "emoji@sw=Emoji", 5, keys("😀 😃 delete")) }

    // A composition that is cut short: by a tap at the start of the text, on what is being composed, beside all
    // fields, and by another field. The logs say what the keyboard does to the text then, and who has it do so.
    let pinyin = "zh_Hans-Pinyin@sw=Pinyin-Simplified;hw=Automatic", zhuyin = "zh_Hant-Zhuyin@sw=Zhuyin;hw=Automatic"
    let kana = "ja_JP-Kana@sw=Kana;hw=Automatic", romaji = "ja_JP-Romaji@sw=QWERTY-Japanese;hw=Automatic", korean = "ko_KR@sw=Korean;hw=Automatic"
    /// At the start of the last field's text, and beside all of them.
    let start = Act.at(26, 280), beside = Act.at(200, 420)
    func cut(_ name: String, _ keyboard: String, _ acts: [Act]) { extra = ["EDITS": "1"]; both(name, keyboard, 5, acts) }
    func testG1PinyinStart() { cut("cut-pinyin-start", pinyin, keys("n i h a o space n i h a o") + [start] + keys("w o space")) }
    func testG2PinyinInside() { cut("cut-pinyin-inside", pinyin, keys("n i h a o") + [.at(41, 280)] + keys("a space")) }
    func testG3PinyinBeside() { cut("cut-pinyin-beside", pinyin, keys("n i h a o") + [beside] + keys("m a space")) }
    func testG4PinyinReturn() { cut("cut-pinyin-return", pinyin, keys("n i h a o return n i h a o") + [.candidate(2)] + keys("space")) }
    func testG5ZhuyinStart() { cut("cut-zhuyin-start", zhuyin, keys("ㄋ ㄧ 三聲、 space ㄋ ㄧ 三聲、 ㄏ ㄠ 三聲、") + [start] + keys("ㄋ ㄧ 三聲、")) }
    func testG6ZhuyinField() { cut("cut-zhuyin-field", zhuyin, keys("ㄋ ㄧ 三聲、 ㄏ ㄠ 三聲、") + [.field(0)] + keys("ㄋ ㄧ 三聲、") + [.field(5)] + keys("ㄏ ㄠ 三聲、")) }
    func testG7KanaStart() { cut("cut-kana-start", kana, keys("か な return か な た") + [start] + keys("あ さ return")) }
    func testG8KanaField() { cut("cut-kana-field", kana, keys("か な た") + [.field(0)] + keys("あ さ") + [.field(5)] + keys("た return")) }
    func testG9RomajiStart() { cut("cut-romaji-start", romaji, keys("k y o u return n i h o n") + [start] + keys("k a return")) }
    func testGARomajiField() { cut("cut-romaji-field", romaji, keys("n i h o n") + [.field(0)] + keys("k y") + [.field(5)] + keys("k a return")) }
    func testGBKoreanStart() { cut("cut-korean-start", korean, keys("ㅎ ㅏ ㄴ space ㄱ ㅡ") + [start] + keys("ㄹ ㅏ")) }
    func testGCRomajiInside() { cut("cut-romaji-inside", romaji, keys("k y o u h a") + [.at(41, 280)] + keys("k a return")) }

    // A finger that does more than a tap while something is composed, "ni hao ni hao" from x 24 to about 120: whether
    // the cursor goes along with it, when, and whether the glass and the menu come.
    func inside(_ name: String, _ keyboard: String, _ acts: [Act]) { extra = ["EDITS": "1", "MOVES": "1"]; both(name, keyboard, 5, acts) }
    let nihao = keys("n i h a o n i h a o")
    func testI1Taps() { inside("inside-taps", pinyin, nihao + [.at(60, 280), .at(60, 280), .at(100, 280), .twice(41, 280)] + keys("w space")) }
    func testI2Hold() { inside("inside-hold", pinyin, nihao + [.press(41, 280, 1.0), .press(41, 280, 1.0), .press(90, 280, 0.3), .press(60, 280, 0.7)] + keys("w space")) }
    func testI3Drag() { inside("inside-drag", pinyin, nihao + [.path([(110, 280), (30, 280), (100, 280)], rests: 0.4, takes: 1.0), .path([(41, 280), (90, 280)], rests: 0.02, takes: 0.25), .path([(60, 280), (300, 280), (60, 400), (41, 280)], rests: 0.4, takes: 0.8)] + keys("w space")) }
    func testI4Into() { inside("inside-into", pinyin, keys("n i h a o space") + nihao + [.path([(26, 280), (110, 280), (70, 280)], rests: 0.4, takes: 1.0), .path([(200, 330), (90, 330), (80, 280)], rests: 0.4, takes: 0.8), .press(200, 330, 0.8)] + keys("w space")) }
    func testI5Romaji() { inside("inside-romaji", romaji, keys("k y o u h a i i") + [.press(41, 280, 1.0), .path([(41, 280), (110, 280), (30, 280)], rests: 0.4, takes: 1.0), .twice(60, 280)] + keys("k a return")) }
    /// A second finger's keys go on while the first one rests in what is composed, or a letter follows at once.
    func testI6Typed() { inside("inside-typed", pinyin, nihao + [.at(41, 280)] + keys("w o") + [.at(26, 280)] + keys("m a space")) }
    /// Who has the keyboard accept a word as its field is left.
    func testI7Left() { extra = ["EDITS": "1", "CALLERS": "45"]; both("inside-left", zhuyin, 5, keys("ㄋ ㄧ 三聲、 ㄏ ㄠ 三聲、") + [.field(0)]) }
    func testI8LeftPinyin() { extra = ["EDITS": "1", "CALLERS": "45"]; both("inside-left-pinyin", pinyin, 5, keys("n i h a o") + [.field(0)]) }

    // How near a finger has to be to what is composed. WebKit takes one up to 66 points from the nearest place in it:
    // https://github.com/WebKit/WebKit/blob/main/Source/WebKit/WebProcess/WebPage/Cocoa/PositionInformationForWebPage.mm
    /// The fifth line of the text is composed, at y 361, below four with a word each.
    let fifth = keys("n i h a o space return n i h a o space return n i h a o space return n i h a o space return n i h a o")
    func far(_ name: String, _ keyboard: String, _ acts: [Act]) { extra = ["EDITS": "1", "MOVES": "1", "CALLERS": "45"]; both(name, keyboard, 5, acts) }
    func testJ1Behind() { for x in [110, 125, 140, 155, 250] { far("far-behind-\(x)", pinyin, keys("n i h a o") + [.at(CGFloat(x), 280)] + keys("w")) } }
    func testJ2Above() { for y in [341, 320, 308, 300, 280] { far("far-above-\(y)", pinyin, fifth + [.at(41, CGFloat(y))] + keys("w")) } }
    func testJ3More() {
        far("far-hold", pinyin, fifth + [.press(41, 280, 0.8)] + keys("w"))
        far("far-twice", pinyin, fifth + [.twice(41, 280)] + keys("w"))
        far("far-drag", pinyin, fifth + [.path([(41, 280), (41, 361), (60, 361)], rests: 0.05, takes: 0.4)] + keys("w"))
        far("far-zhuyin", zhuyin, keys("ㄋ ㄧ 三聲、 ㄏ ㄠ 三聲、") + [.at(250, 280)] + keys("ㄋ"))
        far("far-kana", kana, keys("か な return か な た") + [.at(250, 280)] + keys("あ"))
    }

    /// Eight lines in a field with room for five, of which the last one is composed: whether a finger that goes up or
    /// down there scrolls the text or has the cursor. A quick one down and up, one that rests first, one that comes
    /// down farther away.
    func testJ4Scroll() {
        let again = keys("w delete")
        let paths: [Act] = [.path([(41, 358), (41, 418)], rests: 0.02, takes: 0.25), .path([(41, 358), (41, 298)], rests: 0.02, takes: 0.25),
                            .path([(41, 358), (41, 418)], rests: 0.5, takes: 0.3), .path([(41, 280), (41, 340)], rests: 0.02, takes: 0.25)]
        far("far-scroll", pinyin, keys("return return return return return return return n i h a o") + paths.flatMap { [$0] + again })
    }

    /// Which public way has the keyboard put what it composes into the text, while that keeps the cursor. A button does
    /// it, then the typing goes on.
    func testK1Finish() {
        for way in ["reload", "again", "other"] {
            extra = ["EDITS": "1", "CALLERS": "45", "FINISH": way]
            both("finish-\(way)-zhuyin", zhuyin, 5, keys("ㄋ ㄧ 三聲、 ㄏ ㄠ 三聲、") + [.at(340, 420)] + keys("ㄋ ㄧ"))
            both("finish-\(way)-pinyin", pinyin, 5, keys("n i h a o") + [.at(340, 420)] + keys("w o"))
        }
    }

    /// What our app does itself while a word is composed. A command finishes the word, which should leave the keyboard
    /// where it is, and a page hides the field with it for a second.
    func testK2Own() {
        let words: [(String, String, [Act], [Act], String)] = [("zhuyin", zhuyin, keys("ㄋ ㄧ 三聲、 ㄏ ㄠ 三聲、"), keys("ㄋ ㄧ"), "你好"), ("pinyin", pinyin, keys("n i h a o"), keys("w o"), "nihao")]
        for way in ["word", "hide"] {
            for (language, keyboard, word, next, whole) in words {
                name_ = "own-\(way)-\(language)"; extra = ["EDITS": "1", "CALLERS": "45", "FINISH": way]
                let acts = word + [.at(340, 420)] + (way == "hide" ? [.field(5)] : []) + next
                let states = run("slint", keyboard, 5, acts, 0), at = word.count + (way == "hide" ? 2 : 1)
                note("== \(name_)")
                for (n, state) in states.enumerated() { note("   \(n == 0 ? "at first" : "\(acts[n - 1])"): \(state)") }
                guard states.count > at else { note("NO \(name_): \(states.count) steps"); continue }
                note("\(states[at] == whole + "|" ? "OK" : "NO") \(name_): the word is \"\(states[at])\"")
                let log = (try? String(contentsOfFile: folder + "/log.txt", encoding: .utf8)) ?? ""
                let after = log.components(separatedBy: "FINISH by").dropFirst().joined()
                let moves = after.split(separator: "\n").filter { $0.contains("UIKeyboardWillHide") || $0.contains("WillChangeFrame") && !$0.contains("it stays") }
                if way == "word" && !log.contains("FINISH by word at SlintTextInputView: [") { note("NO \(name_): nothing was being composed") }
                if way == "word" { note("\(moves.isEmpty ? "OK" : "NO") \(name_): the keyboard moved \(moves.count) times \(moves.map { String($0.suffix(120)) })") }
            }
        }
    }

    /// The cursor leaves our field and no other one gets it, by the app's own word or as the page with the field goes:
    /// the keyboard has to go, and to come again. It stays where the app only finishes a word that is being composed,
    /// unlike where UIKit itself takes it from the view and gives it back ("again"). NEXT puts UIKit's usual chain back.
    func testL1Leaves() {
        for (way, next) in [("leave", ""), ("close", ""), ("word", ""), ("again", ""), ("leave", "winit"), ("leave", "refuse"), ("word", "refuse")] {
            name_ = "leaves-\(way)\(next.isEmpty ? "" : "-" + next)"
            extra = ["EDITS": "1", "MOVES": "1", "CALLERS": "45", "FINISH": way, "NEXT": next]
            // The first press opens the page that the second one closes.
            let acts: [Act] = keys(way == "word" ? "n i" : "a") + (way == "close" ? [.at(340, 420)] + keys("b") : []) + [.at(340, 420), .field(5)] + keys("c")
            let states = run("slint", way == "word" ? pinyin : us, 5, acts, 0)
            note("== \(name_)")
            for (n, state) in states.enumerated() { note("   \(n == 0 ? "at first" : "\(acts[n - 1])"): \(state)") }
            let log = (try? String(contentsOfFile: folder + "/log.txt", encoding: .utf8)) ?? ""
            let after = (log.components(separatedBy: "FINISH by").last ?? "").components(separatedBy: "before field 5").first ?? ""
            let goes = after.contains("UIKeyboardWillHide"), wanted = way != "word" && next != "winit"
            if way == "word" && !log.contains("FINISH by word at SlintTextInputView: [") { note("NO \(name_): nothing was being composed") }
            note("\(goes == wanted ? "OK" : "NO") \(name_): the keyboard \(goes ? "goes" : "stays")\(after.contains("UIKeyboardDidShow") ? " and comes again" : "")")
        }
    }

    /// The same over a text that the app draws itself, where an area of its own takes the fingers. The keyboard
    /// stays at the same text view all the while.
    func testH1Drawn() {
        name_ = "drawn"; extra = ["EDITS": "1", "DRAWN": "1"]
        let acts = keys("n i h a o space n i h a o") + [start] + keys("w o space n i") + [.field(5)] + keys("m a space")
        let states = run("slint", pinyin, 5, acts, 0)
        note("== drawn")
        for (n, state) in states.enumerated() { note("   \(n == 0 ? "at first" : "\(acts[n - 1])"): \(state)") }
        let log = (try? String(contentsOfFile: folder + "/log.txt", encoding: .utf8)) ?? ""
        let views = log.split(separator: "\n").filter { $0.contains("THE KEYBOARD IS AT Slint") }.count, hides = log.contains("UIKeyboardWillHide")
        note("\(views == 1 && !hides ? "OK" : "NO") drawn: the keyboard was at \(views) text views\(hides ? " and went away" : "")")
    }

    /// The questions that UIKit asks about a text, put to one of our fields and one of Apple's in the same app.
    func testF1Questions() {
        name_ = "questions"; folder = out + "/questions"
        try? FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o777])
        app.launchEnvironment = ["KIND": "slint", "OUT": folder, "ASK": "1"]
        app.launch()
        let begun = Date()
        while last("asked") != "done" && Date().timeIntervalSince(begun) < 150 { Thread.sleep(forTimeInterval: 0.5) }
        note("\(last("asked") == "done" ? "OK" : "NO") questions: \(last("asked"))")
        shot("end"); app.terminate()
    }

    /// How UIKit goes through the lines of one of our texts, for every range in it.
    func testF2Lines() {
        name_ = "lines"; folder = out + "/lines"
        try? FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o777])
        app.launchEnvironment = ["KIND": "slint", "OUT": folder, "WALK": "1"]
        app.launch()
        let begun = Date()
        while last("asked") != "done" && Date().timeIntervalSince(begun) < 240 { Thread.sleep(forTimeInterval: 0.5) }
        note("\(last("asked") == "done" ? "OK" : "NO") lines: \(last("asked"))")
        shot("end"); app.terminate()
    }
}
