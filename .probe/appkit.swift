import AppKit
// What AppKit does with a direction it is told: a sidebar alone in a split view, as the app makes it, and a question.
setbuf(stdout, nil)
let out = CommandLine.arguments[1], tag = CommandLine.arguments[2]
let app = NSApplication.shared
app.setActivationPolicy(.regular)
app.finishLaunching()
func wait(_ seconds: Double) {
    let end = Date(timeIntervalSinceNow: seconds)
    while Date() < end {
        if let event = app.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 0.05), inMode: .default, dequeue: true) { app.sendEvent(event) }
    }
}
func photo(_ window: NSWindow, _ name: String) {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    p.arguments = ["-x", "-l\(window.windowNumber)", "\(out)/\(tag)-\(name).png"]
    try? p.run()
    p.waitUntilExit()
}
func makeWindow() -> NSWindow {
    let w = NSWindow(contentRect: NSRect(x: 60, y: 200, width: 900, height: 420),
                     styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView], backing: .buffered, defer: false)
    w.titlebarAppearsTransparent = true
    w.titleVisibility = .hidden
    w.isReleasedWhenClosed = false
    w.contentView!.wantsLayer = true
    return w
}
print("== \(tag): the app goes from right to left:", app.userInterfaceLayoutDirection == .rightToLeft)

func sidebar(_ name: String, right: Bool, before: NSUserInterfaceLayoutDirection?, after: NSUserInterfaceLayoutDirection?) {
    let w = makeWindow(), view = w.contentView!, width = 240.0, height = view.bounds.height
    let ground = NSView(frame: NSRect(x: 0, y: 0, width: width, height: height))
    ground.wantsLayer = true
    let inside = NSViewController()
    inside.view = NSView()
    let item = NSSplitViewItem(sidebarWithViewController: inside)
    item.canCollapse = false
    item.isSpringLoaded = false
    let split = NSSplitViewController()
    split.addSplitViewItem(item)
    if let before { split.view.userInterfaceLayoutDirection = before }
    split.view.frame = ground.bounds
    split.view.autoresizingMask = [.width, .height]
    ground.addSubview(split.view)
    view.addSubview(ground)
    func thickness(_ t: Double) { item.minimumThickness = min(item.minimumThickness, t); item.maximumThickness = t; item.minimumThickness = t }
    func edge() { ground.setFrameOrigin(NSPoint(x: right ? view.bounds.width - ground.frame.width : 0, y: 0)) }
    let content = inside.view
    func say(_ what: String) {
        let own = content.convert(content.bounds, to: ground), all = content.convert(content.bounds, to: nil)
        print("\(name) \(what): room left \(own.minX) right \(ground.frame.width - own.maxX) below \(own.minY), in the window \(all.minX) to \(all.maxX) of \(view.bounds.width)")
    }
    edge()
    thickness(width)
    ground.layoutSubtreeIfNeeded()
    let margin = max(0, min(16, content.convert(content.bounds, to: ground).minY))
    if margin > 0 {
        ground.setFrameSize(NSSize(width: width - margin, height: height))
        edge()
        thickness(width - 2 * margin)
        ground.layoutSubtreeIfNeeded()
    }
    say("made")
    if let after {
        split.view.userInterfaceLayoutDirection = after
        split.view.needsLayout = true
        ground.layoutSubtreeIfNeeded()
        say("turned")
    }
    w.makeKeyAndOrderFront(nil)
    app.activate(ignoringOtherApps: true)
    wait(0.7)
    say("shown")
    photo(w, "sidebar-\(name)")
    w.close()
}
sidebar("as-it-is", right: false, before: nil, after: nil)
sidebar("right-untold", right: true, before: nil, after: nil)
sidebar("right-told-before", right: true, before: .rightToLeft, after: nil)
sidebar("right-told-later", right: true, before: .leftToRight, after: .rightToLeft)
sidebar("left-told-later", right: false, before: .rightToLeft, after: .leftToRight)

func turn(_ view: NSView) {
    view.userInterfaceLayoutDirection = .rightToLeft
    view.subviews.forEach(turn)
}
func question(_ name: String, _ change: (NSAlert) -> Void) {
    let w = makeWindow()
    w.makeKeyAndOrderFront(nil)
    let a = NSAlert()
    a.messageText = "Delete this folder?"
    a.informativeText = "The messages in it go to the trash, where they stay for thirty days."
    for title in ["Delete", "Archive first", "Cancel"] { a.addButton(withTitle: title) }
    change(a)
    a.beginSheetModal(for: w)
    wait(0.9)
    func list(_ v: NSView) {
        if v is NSButton || v is NSTextField || v is NSImageView {
            let f = v.convert(v.bounds, to: nil)
            print("  \(type(of: v)) x \(Int(f.minX)) to \(Int(f.maxX)), y \(Int(f.minY))", (v as? NSButton)?.title ?? (v as? NSTextField)?.stringValue.prefix(20).description ?? "")
        }
        v.subviews.forEach(list)
    }
    print("question \(name), \(Int(a.window.frame.width)) wide")
    list(a.window.contentView!)
    photo(a.window, "question-\(name)")
    w.endSheet(a.window)
    wait(0.4)
    w.close()
}
question("as-it-is") { _ in }
question("views-told") { a in
    a.layout()
    turn(a.window.contentView!)
    a.window.contentView!.needsUpdateConstraints = true
    a.window.contentView!.needsLayout = true
}
