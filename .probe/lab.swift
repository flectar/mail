// lab.swift: an app that, like ours, drops its Dock icon once its window is closed, in several ways.
import AppKit
let env = ProcessInfo.processInfo.environment
let here = URL(fileURLWithPath: Bundle.main.bundlePath).deletingLastPathComponent()
let way = (try? String(contentsOf: here.appendingPathComponent("lab.way"), encoding: .utf8)) ?? "policy"
let log = here.appendingPathComponent("lab.log")
var closed = Date()
func note(_ s: String) {
    let line = "\(Int(Date().timeIntervalSince(closed) * 1000)) \(s) active=\(NSApp.isActive) hidden=\(NSApp.isHidden) policy=\(NSApp.activationPolicy().rawValue)\n"
    if let h = try? FileHandle(forWritingTo: log) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() } else { try? line.write(to: log, atomically: true, encoding: .utf8) }
}
func after(_ s: Double, _ f: @escaping () -> Void) { DispatchQueue.main.asyncAfter(deadline: .now() + s, execute: f) }
class Lab: NSObject, NSApplicationDelegate, NSWindowDelegate {
    var window: NSWindow?, item: NSStatusItem?, waiting: (() -> Void)?
    func applicationDidFinishLaunching(_ n: Notification) {
        NSApp.setActivationPolicy(.regular)
        item = NSStatusBar.system.statusItem(withLength: 30); item?.button?.title = "L"
        for name in [NSApplication.didResignActiveNotification, NSApplication.didBecomeActiveNotification, NSApplication.didHideNotification] {
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: nil) { _ in
                note(name.rawValue)
                if name == NSApplication.didResignActiveNotification, let go = self.waiting { self.waiting = nil; go() }
            }
        }
        show()
    }
    func show() {
        let w = NSWindow(contentRect: NSRect(x: 100, y: 500, width: 500, height: 300), styleMask: [.titled, .closable], backing: .buffered, defer: false)
        w.title = "Lab"; w.isReleasedWhenClosed = false; w.delegate = self; window = w
        w.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true)
    }
    func applicationShouldHandleReopen(_ s: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if window == nil { NSApp.setActivationPolicy(.regular); NSApp.unhideWithoutActivation(); show() }
        return false
    }
    func accessory() { note("policy \(NSApp.setActivationPolicy(.accessory))") }
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        closed = Date(); note("-- close, \(way)"); sender.orderOut(nil); window = nil
        DispatchQueue.main.async { self.go() }
        return false
    }
    func go() {
        switch way {
        case "nothing": break
        case "policy": accessory()
        case "hide_policy": NSApp.hide(nil); accessory()
        case "hide_only": NSApp.hide(nil)
        case "hide_resign_policy":
            waiting = { DispatchQueue.main.async { self.accessory() } }; NSApp.hide(nil)
            after(0.5) { if let go = self.waiting { self.waiting = nil; note("no resign"); go() } }
        case "hide_later_policy": NSApp.hide(nil); after(0.2) { self.accessory() }
        case "policy_hide": accessory(); NSApp.hide(nil)
        case "policy_later_hide": accessory(); after(0.1) { NSApp.hide(nil) }
        case "deactivate_policy": NSApp.deactivate(); accessory()
        default: note("unknown way")
        }
        for s in [0.05, 0.2, 1.0] { after(s) { note("later") } }
    }
}
let app = NSApplication.shared, lab = Lab()
app.delegate = lab; app.run()
