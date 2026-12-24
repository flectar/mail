import XCTest

final class TapTests: XCTestCase {
    let out = ProcessInfo.processInfo.environment["OUT"]!
    let app = XCUIApplication()
    func note(_ s: String) {
        let line = "--- \(s)\n", path = out + "/log.txt"
        if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() } else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
    }
    func parts(_ n: Int, side: Bool = false) {
        continueAfterFailure = true
        app.launchEnvironment["OUT"] = out; app.launchEnvironment["PARTS"] = "\(n)"
        XCUIDevice.shared.orientation = side ? .landscapeLeft : .portrait
        app.launch(); Thread.sleep(forTimeInterval: 2)
        let bar = XCUIApplication(bundleIdentifier: "com.apple.springboard").statusBars.firstMatch
        note("== \(n) part(s)\(side ? ", sideways" : ""): status bar \(bar.exists ? "\(bar.frame)" : "none"), app \(app.frame)")
        for x in [0.1, 0.35, 0.65, 0.9, 0.1] {
            note("a tap at \(x)")
            if bar.exists && bar.frame.height > 0 { bar.coordinate(withNormalizedOffset: CGVector(dx: x, dy: 0.5)).tap() }
            else { app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: app.frame.width * x, dy: 10)).tap() }
            Thread.sleep(forTimeInterval: 1.5)
        }
    }
    func test1() { parts(1) }
    func test2() { parts(2) }
    func test3() { parts(8) }
    func test4() { parts(1, side: true) }
    func test5() { parts(8, side: true) }
}
