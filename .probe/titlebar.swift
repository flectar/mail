import AppKit
// Which side AppKit puts a window's buttons on, and what an app can ask before it has a window.
let app = NSApplication.shared
let early = app.userInterfaceLayoutDirection == .rightToLeft
app.setActivationPolicy(.regular)
app.finishLaunching()
let late = app.userInterfaceLayoutDirection == .rightToLeft
let w = NSWindow(contentRect: NSRect(x: 60, y: 200, width: 900, height: 420),
                 styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView], backing: .buffered, defer: false)
w.titlebarAppearsTransparent = true
w.titleVisibility = .hidden
w.isReleasedWhenClosed = false
let unseen = w.standardWindowButton(.closeButton)!
let first = unseen.convert(unseen.bounds, to: nil).minX
w.makeKeyAndOrderFront(nil)
let end = Date(timeIntervalSinceNow: 0.6)
while Date() < end {
    if let event = app.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 0.05), inMode: .default, dequeue: true) { app.sendEvent(event) }
}
let close = w.standardWindowButton(.closeButton)!
let x = close.convert(close.bounds, to: nil).minX
func side(_ right: Bool) -> String { right ? "right" : "left " }
let runs = Bundle.main.preferredLocalizations.first ?? "-"
print("buttons \(side(x > 450)) (x \(Int(x)), before it shows \(Int(first)))",
      "| app's direction \(side(early)) then \(side(late))",
      "| title bar's \(side(w.windowTitlebarLayoutDirection == .rightToLeft))",
      "| view's \(side(w.contentView!.userInterfaceLayoutDirection == .rightToLeft))",
      "| runs in \(runs), first of the Mac's \(Locale.preferredLanguages.first ?? "-")")
