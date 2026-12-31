// menu VARIANT START_MS : what an Edit menu costs at the launch. START_MS is the wall clock just before the program was started.
// 5 no Edit menu, 6 an Edit menu that is empty until it is opened, 7 no Edit menu but a view that takes text and has the focus, 8 that view after one key, 9 the usual Edit menu, that view and one key.
// 1 Edit menu before finishLaunching, 2 the same under another title and without the usual actions, 3 Edit menu without the Writing Tools items, 4 Edit menu one turn after the first picture.
import AppKit
import MachO

let variant = Int(CommandLine.arguments[1])!
let started = Double(CommandLine.arguments[2])!
var marks: [String: Double] = [:]
func mark(_ name: String) {
    if marks[name] == nil { marks[name] = Date().timeIntervalSince1970 * 1000 - started }
}
func cpu() -> Double {
    var u = rusage()
    getrusage(RUSAGE_SELF, &u)
    return Double(u.ru_utime.tv_sec + u.ru_stime.tv_sec) * 1000 + Double(u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1000
}
func footprint() -> Double {
    var info = task_vm_info_data_t()
    var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<natural_t>.size)
    let result = withUnsafeMutablePointer(to: &info) {
        $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
            task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
        }
    }
    return result == KERN_SUCCESS ? Double(info.phys_footprint) / 1e6 : -1
}
func libraries() -> [String] {
    (0..<_dyld_image_count()).compactMap { i in
        _dyld_get_image_name(i).map { (String(cString: $0) as NSString).lastPathComponent }
    }
}
func writingTools() -> Bool {
    for i in 0..<_dyld_image_count() {
        if let name = _dyld_get_image_name(i), String(cString: name).contains("WritingTools") { return true }
    }
    return false
}

final class Target: NSObject {
    @objc func other(_ sender: Any?) {}
}
let target = Target()
let bar = NSMenu()
var edit: NSMenu? = nil

@MainActor func addMenu(_ menu: NSMenu, _ title: String) {
    let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
    item.submenu = menu
    bar.addItem(item)
}
final class Filler: NSObject, NSMenuDelegate {
    func menuNeedsUpdate(_ menu: NSMenu) {
        if menu.items.isEmpty { menu.addItem(NSMenuItem(title: "Copy", action: Selector(("copy:")), keyEquivalent: "c")) }
    }
}
let filler = Filler()
@MainActor func addEmptyEdit() {
    let menu = NSMenu(title: "Edit")
    menu.delegate = filler
    addMenu(menu, "Edit")
    edit = menu
}
@MainActor func addEdit() {
    let usual = variant != 2
    let menu = NSMenu(title: usual ? "Edit" : "Change")
    if variant == 3 {
        if #available(macOS 15.2, *) { menu.automaticallyInsertsWritingToolsItems = false }
    }
    let items: [(String, String, String)] = [
        ("Undo", "undo:", "z"), ("Redo", "redo:", "Z"), ("Cut", "cut:", "x"), ("Copy", "copy:", "c"),
        ("Paste", "paste:", "v"), ("Select All", "selectAll:", "a"),
    ]
    for (title, action, key) in items {
        let item = NSMenuItem(title: usual ? title : "Item " + key, action: usual ? Selector((action)) : #selector(Target.other(_:)), keyEquivalent: key)
        if !usual { item.target = target }
        menu.addItem(item)
    }
    addMenu(menu, menu.title)
    edit = menu
}
@MainActor func titles() -> String {
    guard let menu = edit else { return "none" }
    return menu.items.map { $0.isSeparatorItem ? "-" : $0.title }.joined(separator: ", ")
}

final class Launching: NSApplication {
    override func finishLaunching() {
        mark("before")
        super.finishLaunching()
        mark("launched")
        toolsAtLaunch = writingTools()
        itemsAtLaunch = titles()
    }
}
var toolsAtLaunch = false
var itemsAtLaunch = ""

/// A plain view that takes text, as winit's does.
final class Typing: NSView, NSTextInputClient {
    var typed = ""
    override var acceptsFirstResponder: Bool { true }
    override func draw(_ rect: NSRect) { painted(rect) }
    override func keyDown(with event: NSEvent) { interpretKeyEvents([event]) }
    override func doCommand(by selector: Selector) {}
    func insertText(_ string: Any, replacementRange: NSRange) { typed += (string as? String) ?? "" }
    func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {}
    func unmarkText() {}
    func selectedRange() -> NSRange { NSRange(location: 0, length: 0) }
    func markedRange() -> NSRange { NSRange(location: NSNotFound, length: 0) }
    func hasMarkedText() -> Bool { false }
    func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? { nil }
    func validAttributesForMarkedText() -> [NSAttributedString.Key] { [] }
    func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect { window?.convertToScreen(NSRect(x: 20, y: 20, width: 2, height: 16)) ?? .zero }
    func characterIndex(for point: NSPoint) -> Int { 0 }
}
@MainActor func pressKey() {
    guard let w = window, let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: w.windowNumber, context: nil, characters: "a", charactersIgnoringModifiers: "a", isARepeat: false, keyCode: 0) else { return }
    w.sendEvent(event)
}
@MainActor func painted(_ rect: NSRect) {
    NSColor.systemBlue.setFill()
    rect.fill()
    if marks["picture"] != nil { return }
    mark("picture")
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            if variant == 4 {
                let began = Date().timeIntervalSince1970 * 1000
                addEdit()
                addingTook = Date().timeIntervalSince1970 * 1000 - began
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 3.0) {
            MainActor.assumeIsolated {
                restMB = footprint()
                restLibraries = libraries()
                if variant == 8 || variant == 9 { pressKey() }
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 3.0) { MainActor.assumeIsolated { finish() } }
        }
    }
}
var restMB = 0.0
var restLibraries: [String] = []

final class Plain: NSView {
    override func draw(_ rect: NSRect) { painted(rect) }
}
var addingTook = 0.0
var cpuAtTurn = 0.0
var window: NSWindow? = nil

final class Delegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        let w = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 600, height: 400), styleMask: [.titled, .closable], backing: .buffered, defer: false)
        w.title = "Menu test"
        window = w
        let view: NSView = variant >= 7 ? Typing() : Plain()
        w.contentView = view
        w.makeKeyAndOrderFront(nil)
        if variant >= 7 {
            NSApp.activate(ignoringOtherApps: true)
            w.makeFirstResponder(view)
        }
    }
}

@MainActor func finish() {
    var out: [String: Any] = marks
    let view = window?.contentView as? Typing
    out["variant"] = variant
    out["adding"] = addingTook
    out["cpu_at_turn"] = cpuAtTurn
    out["cpu_end"] = cpu()
    out["mb_rest"] = restMB
    out["mb_end"] = footprint()
    out["libraries_rest"] = restLibraries
    out["libraries_end"] = libraries()
    out["tools_at_launch"] = toolsAtLaunch
    out["tools_at_end"] = writingTools()
    out["items_at_launch"] = itemsAtLaunch
    out["items_at_end"] = titles()
    out["typed"] = view?.typed ?? ""
    out["key_window"] = window?.isKeyWindow ?? false
    let data = try! JSONSerialization.data(withJSONObject: out)
    print(String(data: data, encoding: .utf8)!)
    fflush(stdout)
    try? data.write(to: URL(fileURLWithPath: "/tmp/menu-\(variant).json"))
    if CommandLine.arguments.count > 3 { sleep(60) }
    exit(0)
}

let app = Launching.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
let own = NSMenu(title: "Menu test")
own.addItem(NSMenuItem(title: "Quit", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q"))
MainActor.assumeIsolated { addMenu(own, "Menu test") }
if [1, 2, 3, 9].contains(variant) { MainActor.assumeIsolated { addEdit() } }
if variant == 6 { MainActor.assumeIsolated { addEmptyEdit() } }
app.mainMenu = bar
let watcher = CFRunLoopObserverCreateWithHandler(nil, CFRunLoopActivity.beforeWaiting.rawValue, true, 0) { _, _ in
    if marks["launched"] != nil && marks["turn"] == nil {
        mark("turn")
        cpuAtTurn = cpu()
    }
}
CFRunLoopAddObserver(CFRunLoopGetMain(), watcher, CFRunLoopMode.commonModes)
app.run()
