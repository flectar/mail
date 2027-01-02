// The app itself in a simulator, with real touches. Slint draws its own parts, so they are found by their place,
// and UIKit's menus, alerts and keyboard by their name.
import UIKit
import XCTest

class RealCase: XCTestCase {
    let env = ProcessInfo.processInfo.environment
    var out: String { env["OUT"]! }
    let app = XCUIApplication(bundleIdentifier: "com.flectar.mail")
    /// The screen's size as the app was started, held upright.
    var wide: CGFloat = 393, high: CGFloat = 852

    func note(_ s: String) {
        let line = "\(s)\n", path = out + "/log.txt"
        if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() } else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
    }
    func say(_ good: Bool, _ s: String) { note("\(good ? "OK " : "NO ") \(s)") }
    func screen(_ x: CGFloat, _ y: CGFloat) -> XCUICoordinate { app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: x, dy: y)) }
    /// A place on the screen. One below zero counts from the screen's end.
    func tap(_ x: CGFloat, _ y: CGFloat, wait: TimeInterval = 1.2) { touch(x < 0 ? wide + x : x, y < 0 ? high + y : y); pause(wait) }
    func touch(_ x: CGFloat, _ y: CGFloat) { screen(x, y).tap() }
    func hold(_ x: CGFloat, _ y: CGFloat, for time: TimeInterval = 1.6) { screen(x, y).press(forDuration: time); pause(1.2) }
    func pause(_ s: TimeInterval) { Thread.sleep(forTimeInterval: s) }
    /// A picture of the screen that the app is on. A folding iPhone has two.
    func photo() -> XCUIScreenshot { XCUIScreen.main.screenshot() }
    func shot(_ name: String) { try? photo().pngRepresentation.write(to: URL(fileURLWithPath: out + "/\(name).png")) }
    /// The same, to compare with another one.
    func see(_ name: String) -> UIImage { let now = photo(); try? now.pngRepresentation.write(to: URL(fileURLWithPath: out + "/\(name).png")); return now.image }
    /// How far two pictures of the screen are apart, from 0 to 1, without the status bar and its clock.
    func apart(_ a: UIImage, _ b: UIImage) -> Double {
        func points(_ image: UIImage) -> [UInt8] {
            let w = 98, h = 212
            var data = [UInt8](repeating: 0, count: w * h * 4)
            data.withUnsafeMutableBytes { room in
                let c = CGContext(data: room.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
                if let picture = image.cgImage { c?.draw(picture, in: CGRect(x: 0, y: 0, width: w, height: h)) }
            }
            return Array(data[(w * 4 * 16)...])
        }
        let p = points(a), q = points(b)
        return zip(p, q).reduce(0.0) { $0 + abs(Double($1.0) - Double($1.1)) } / 255 / Double(p.count)
    }
    /// How many points of the page, as the phone is held now, differ above a height.
    func changed(_ a: UIImage, _ b: UIImage, above end: CGFloat) -> Int {
        let size = app.frame.size, w = Int(size.width), h = Int(size.height)
        func points(_ image: UIImage) -> [UInt8] {
            let form = UIGraphicsImageRendererFormat()
            form.scale = 1
            let turned = UIGraphicsImageRenderer(size: size, format: form).image { _ in image.draw(in: CGRect(origin: .zero, size: size)) }
            var data = [UInt8](repeating: 0, count: w * h * 4)
            data.withUnsafeMutableBytes { room in
                let c = CGContext(data: room.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
                if let picture = turned.cgImage { c?.draw(picture, in: CGRect(x: 0, y: 0, width: w, height: h)) }
            }
            return Array(data[..<(w * 4 * min(h, max(0, Int(end))))])
        }
        let p = points(a), q = points(b)
        var count = 0
        for n in stride(from: 0, to: min(p.count, q.count), by: 4) where max(abs(Int(p[n]) - Int(q[n])), abs(Int(p[n + 1]) - Int(q[n + 1])), abs(Int(p[n + 2]) - Int(q[n + 2]))) > 40 { count += 1 }
        return count
    }
    func same(_ a: UIImage, _ b: UIImage, _ s: String) { let d = apart(a, b); say(d < 0.02, "\(s) (\(String(format: "%.4f", d)) apart)") }
    func other(_ a: UIImage, _ b: UIImage, _ s: String, by least: Double = 0.03) { let d = apart(a, b); say(d > least, "\(s) (\(String(format: "%.4f", d)) apart)") }
    /// A finger from the screen's left edge to a part of its width.
    func swipe(to part: CGFloat, _ speed: XCUIGestureVelocity = .default, hold: TimeInterval = 0) {
        app.coordinate(withNormalizedOffset: CGVector(dx: 0, dy: 0.5)).press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: part, dy: 0.5)), withVelocity: speed, thenHoldForDuration: hold)
        pause(1.4)
    }
    /// What UIKit itself shows: menus and alerts.
    @discardableResult func native(_ name: String) -> [String] {
        shot(name)
        let alerts = app.alerts.allElementsBoundByIndex.map { a in "alert \"\(a.label)\" \(a.staticTexts.allElementsBoundByIndex.map(\.label)) buttons \(a.buttons.allElementsBoundByIndex.map(\.label))" }
        let all = app.buttons.allElementsBoundByIndex, labels = all.map(\.label)
        let buttons = all.map { "\"\($0.label)\"\($0.isEnabled ? "" : " off")\($0.isSelected ? " on" : "") \(Int($0.frame.minX)),\(Int($0.frame.minY)) \(Int($0.frame.width))x\(Int($0.frame.height))" }
        note("\(name): alerts \(alerts) buttons \(buttons)")
        return labels
    }
    @discardableResult func choose(_ label: String, wait: TimeInterval = 1.4) -> Bool {
        let b = app.buttons[label].firstMatch
        guard b.waitForExistence(timeout: 2) else { say(false, "an entry \"\(label)\""); return false }
        b.tap(); pause(wait); return true
    }
    /// A tap on the page beside a menu or a list, which closes it.
    func beside() { screen(24, high * 0.62).tap(); pause(1.4) }
    /// The keyboard's place while it's on the screen. Its first showing explains itself.
    @discardableResult func keyboard(_ when: String) -> CGRect? {
        let tip = app.buttons["Continue"].firstMatch
        if tip.exists { note("the keyboard's tip"); tip.tap(); pause(1) }
        let k = app.keyboards.firstMatch
        guard k.exists, k.frame.height > 80 else { note("\(when): no keyboard"); return nil }
        note("\(when): keyboard at \(k.frame)"); return k.frame
    }
    /// The keyboard's key at its right end, which has another name in a search.
    var returnKey: XCUIElement {
        let keys = app.keyboards.firstMatch.buttons
        for name in ["return", "Return", "search", "Search"] where keys[name].firstMatch.exists { return keys[name].firstMatch }
        return app.buttons["return"].firstMatch
    }
    /// With the keyboard on the screen, or as one that is plugged in.
    func type(_ text: String) {
        keyboard("typing \"\(text.prefix(12))\"")
        for letter in text {
            let name = letter == " " ? "space" : String(letter)
            var key = letter == "\n" ? returnKey : app.keys[name].firstMatch
            // At a sentence's start the keyboard shows capital letters, and its keys have their names.
            if letter != "\n" && !key.exists { key = app.keys[name.uppercased()].firstMatch }
            if key.exists && key.isHittable { key.tap() } else {
                // iOS puts its own keyboard away for such a key.
                note("a hardware key for \(letter == "\n" ? "Return" : name)"); app.typeKey(String(letter), modifierFlags: [])
            }
        }
        pause(0.6)
    }
    func start(_ look: String, _ theme: String, dark: Bool = false, also: [String: String] = [:]) {
        app.terminate()
        ask("appearance", dark ? "dark" : "light")
        XCUIDevice.shared.orientation = .portrait
        let files = FileManager.default, data = env["DATA"]! + "/Library/Application Support/Flectar"
        try? files.removeItem(atPath: data)
        do {
            try files.createDirectory(atPath: data, withIntermediateDirectories: true)
            try files.copyItem(atPath: env["SEEDS"]! + "/\(theme).db", toPath: data + "/flectar-mail.db")
        } catch { note("NO seed \(error)") }
        app.launchEnvironment = ["FLECTAR_LOOK": look, "FLECTAR_STARTUP_METRICS": "1"].merging(also) { $1 }
        let begun = Date()
        app.launch()
        note("== \(look), theme \(theme), phone \(dark ? "dark" : "light"): started in \(String(format: "%.1f", Date().timeIntervalSince(begun))) s, window \(app.frame)")
        wide = app.frame.width; high = app.frame.height
        pause(5)
        let system = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        for word in ["Don’t Allow", "Don't Allow", "Not Now"] where system.buttons[word].exists { note("the system asked, \(word)"); system.buttons[word].tap(); pause(1) }
    }
    /// Turns the phone with a new message open and writes into it. Above the keyboard there is room for
    /// one row, the text and Send.
    func sideways(_ i: String) {
        XCUIDevice.shared.orientation = .landscapeLeft
        pause(1); shot(i + "0-turned-1s"); pause(2); keyboard(i + "0-turned"); let turned = see(i + "0-turned-3s")
        let size = app.frame.size
        note("\(i): the app is \(size)")
        let keys = keyboard(i + "1-to")
        say(keys != nil, "\(i): the keyboard is there sideways too")
        let end = keys?.minY ?? size.height
        type("to"); let to = see(i + "1-to-typed")
        say(changed(turned, to, above: end) > 60, "\(i): what is typed into To shows")
        // The text is between the one row and Send.
        screen(size.width / 2, 120).tap(); pause(1.6)
        let text = see(i + "2-text"); type("sideways")
        say(changed(text, see(i + "3-text-typed"), above: end) > 120, "\(i): and so does the text")
        // Subject is right above it now.
        screen(size.width / 2, 40).tap(); pause(1.6)
        let row = see(i + "4-row"); type("topic")
        say(changed(row, see(i + "5-row-typed"), above: end) > 60, "\(i): and the subject")
        screen(size.width / 2, 45).press(forDuration: 0.05, thenDragTo: screen(size.width / 2, 190)); pause(1.4); shot(i + "6-rows-scrolled")
        XCUIDevice.shared.orientation = .portrait; pause(3); keyboard(i + "7-upright"); shot(i + "7-upright")
    }
    /// A setting of the phone's own, which real.sh changes as it finds the file.
    func ask(_ setting: String, _ value: String) {
        let files = FileManager.default, done = out + "/done"
        try? files.removeItem(atPath: done)
        _ = files.createFile(atPath: out + "/ask-\(setting)-\(value)", contents: nil)
        // The Mac can be busy for a while.
        for _ in 0..<360 where !files.fileExists(atPath: done) { pause(0.25) }
        if !files.fileExists(atPath: done) { say(false, "\(setting) is \(value)") }
    }
    func contrast(_ on: Bool) { ask("increase_contrast", on ? "enabled" : "disabled"); pause(2.5) }
    func phone(dark: Bool) { ask("appearance", dark ? "dark" : "light"); pause(3) }
    /// An iPad's keyboard has a key that puts it away. A tap into the text it was for brings it back.
    func keyboardAgain() {
        let away = app.buttons["Hide keyboard"].firstMatch
        guard away.waitForExistence(timeout: 2) else {
            say(false, "the key that hides the keyboard, among \(app.keyboards.buttons.allElementsBoundByIndex.map(\.label))"); return
        }
        away.tap(); pause(1.6)
        say(keyboard("after its own key") == nil, "its own key puts the iPad's keyboard away"); shot("p10-keyboard-away")
        tap(wide / 2, high * 0.5, wait: 1.6)
        say(keyboard("after a tap into the text") != nil, "a tap into the text brings the keyboard back"); shot("p11-keyboard-again")
    }
    override func setUp() { continueAfterFailure = true }
}
