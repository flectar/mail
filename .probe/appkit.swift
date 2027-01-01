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
    let content = inside.view
    // As src/platform/system_sidebar.rs does, by where the panel is.
    func edge(_ margin: Double) {
        let panel = content.convert(content.bounds, to: ground)
        ground.setFrameOrigin(NSPoint(x: right ? view.bounds.width - margin - panel.maxX : margin - panel.minX, y: 0))
    }
    func say(_ what: String) {
        let own = content.convert(content.bounds, to: ground), all = content.convert(content.bounds, to: nil)
        print("\(name) \(what): room left \(own.minX) right \(ground.frame.width - own.maxX) below \(own.minY), in the window \(all.minX) to \(all.maxX) of \(view.bounds.width)")
    }
    thickness(width)
    ground.layoutSubtreeIfNeeded()
    edge(0)
    let margin = max(0, min(16, content.convert(content.bounds, to: ground).minY))
    if margin > 0 {
        ground.setFrameSize(NSSize(width: width - margin, height: height))
        thickness(width - 2 * margin)
        ground.layoutSubtreeIfNeeded()
        edge(margin)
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

// How the arrow keys, Home, End, Shift, a click and typing work in the Mac's own text view, where two directions meet.
func texts() {
    let w = NSWindow(contentRect: NSRect(x: 60, y: 200, width: 500, height: 200), styleMask: [.titled], backing: .buffered, defer: false)
    w.isReleasedWhenClosed = false
    func indicator(_ v: NSView) -> NSView? {
        if String(describing: type(of: v)).contains("InsertionIndicator") { return v }
        for s in v.subviews { if let found = indicator(s) { return found } }
        return nil
    }
    func walk(_ name: String, _ text: String, _ old: Bool, _ width: Double? = nil) {
        let v = NSTextView(usingTextLayoutManager: !old)
        v.frame = NSRect(x: 20, y: 20, width: width ?? 400, height: 160)
        v.isEditable = true
        v.font = NSFont.systemFont(ofSize: 20)
        w.contentView!.addSubview(v)
        w.makeFirstResponder(v)
        func fresh() { v.string = text; v.font = NSFont.systemFont(ofSize: 20); v.baseWritingDirection = .natural; v.alignment = .natural }
        let length = (text as NSString).length
        func at(_ i: Int) { v.setSelectedRange(NSRange(location: i, length: 0)) }
        func place() -> String {
            wait(0.03)
            guard let i = indicator(v), !i.isHidden else { return "?" }
            return String(Int(i.convert(i.bounds, to: v).midX.rounded()))
        }
        func press(_ action: Selector, _ start: Int, _ range: Bool = false, _ drawn: Bool = false) -> String {
            fresh(); at(start)
            var said: [String] = [], last = v.selectedRange()
            for _ in 0..<24 {
                v.doCommand(by: action)
                let r = v.selectedRange()
                if r == last { break }
                last = r
                said.append((range ? "\(r.location)-\(r.location + r.length)" : "\(r.location)") + (drawn ? "@" + place() : ""))
            }
            return said.joined(separator: " ")
        }
        print("\(name), \(length) long\(old ? ", TextKit 1" : ""), \(width.map { "\($0) wide" } ?? "one line")")
        print("  Right from the start:", press(#selector(NSResponder.moveRight(_:)), 0, false, true))
        print("  Left from the start: ", press(#selector(NSResponder.moveLeft(_:)), 0, false, true))
        print("  Right from the end:  ", press(#selector(NSResponder.moveRight(_:)), length, false, true))
        print("  Left from the end:   ", press(#selector(NSResponder.moveLeft(_:)), length, false, true))
        print("  Shift Right from the start:", press(#selector(NSResponder.moveRightAndModifySelection(_:)), 0, true))
        print("  Shift Left from the start: ", press(#selector(NSResponder.moveLeftAndModifySelection(_:)), 0, true))
        print("  Option Right from the start:", press(#selector(NSResponder.moveWordRight(_:)), 0), " Option Left from the end:", press(#selector(NSResponder.moveWordLeft(_:)), length))
        fresh(); at(0); v.doCommand(by: #selector(NSResponder.moveToEndOfLine(_:)))
        let end = "\(v.selectedRange().location)@\(place())"
        v.doCommand(by: #selector(NSResponder.moveToBeginningOfLine(_:)))
        print("  End:", end, " Home:", "\(v.selectedRange().location)@\(place())")
        for (side, x) in [("left", 2.0), ("right", Double(v.bounds.width) - 2)] {
            print("  a click at the \(side):", v.characterIndexForInsertion(at: NSPoint(x: x, y: 12)), terminator: "")
        }
        print("")
        for (what, letters) in [("a Hebrew letter", "\u{5ea}"), ("a Latin letter", "x"), ("a digit", "7"), ("a comma", ",")] {
            fresh(); at(length)
            let before = place()
            v.insertText(letters, replacementRange: NSRange(location: NSNotFound, length: 0))
            print("  \(what) typed at the end: the cursor goes from \(before) to \(place())", terminator: ";")
        }
        print("")
        v.removeFromSuperview()
    }
    w.makeKeyAndOrderFront(nil)
    app.activate(ignoringOtherApps: true)
    wait(0.5)
    let A = "\u{5d0}", B = "\u{5d1}", G = "\u{5d2}", D = "\u{5d3}"
    for old in [false, true] {
        walk("Hi ABG", "Hi \(A)\(B)\(G)", old)
        walk("ab AB c", "ab \(A)\(B) c", old)
        walk("ABGD 17", "\(A)\(B)\(G)\(D) 17", old)
        walk("A 5 B", "\(A) 5 \(B)", old)
        walk("12 AB", "12 \(A)\(B)", old)
        walk("ab AB 12 c", "ab \(A)\(B) 12 c", old)
        walk("AB, new line, ab", "\(A)\(B)\nab", old)
        walk("12 AB GD in two lines", "12 \(A)\(B) \(G)\(D)", old, 70)
    }
    w.close()
}
if tag == "ltr" { texts() }
