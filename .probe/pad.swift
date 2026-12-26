// pad.swift FILE: an editor with one window. FILE always has what was typed.
import AppKit
class Pad: NSObject, NSApplicationDelegate, NSTextViewDelegate {
    var window: NSWindow!, view: NSTextView!
    let file = URL(fileURLWithPath: Bundle.main.bundlePath).deletingLastPathComponent().appendingPathComponent("pad.txt")
    func applicationDidFinishLaunching(_ n: Notification) {
        window = NSWindow(contentRect: NSRect(x: 900, y: 400, width: 500, height: 300), styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.title = "Pad"
        view = NSTextView(frame: window.contentView!.bounds); view.font = .systemFont(ofSize: 24); view.delegate = self
        window.contentView!.addSubview(view); window.makeKeyAndOrderFront(nil); window.makeFirstResponder(view)
        NSApp.activate(ignoringOtherApps: true); textDidChange(n)
    }
    func textDidChange(_ n: Notification) { try? view.string.write(to: file, atomically: true, encoding: .utf8) }
}
let app = NSApplication.shared, pad = Pad()
app.delegate = pad; app.setActivationPolicy(.regular); app.run()
