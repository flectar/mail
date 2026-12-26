// Small commands for the photographs: the pointer, keys, windows, the desktop.
import AppKit
import ApplicationServices
import Carbon

let a = CommandLine.arguments
func num(_ i: Int) -> Double { Double(a[i])! }
func post(_ t: CGEventType, _ p: CGPoint, _ b: CGMouseButton = .left) {
    CGEvent(mouseEventSource: nil, mouseType: t, mouseCursorPosition: p, mouseButton: b)!.post(tap: .cghidEventTap)
    usleep(40_000)
}
func attribute(_ e: AXUIElement, _ n: String) -> AnyObject? {
    var v: AnyObject?
    return AXUIElementCopyAttributeValue(e, n as CFString, &v) == .success ? v : nil
}
func windows(_ pid: pid_t) -> [AXUIElement] {
    let app = AXUIElementCreateApplication(pid)
    return (attribute(app, kAXWindowsAttribute) as? [AXUIElement]) ?? []
}
func frame(_ e: AXUIElement) -> CGRect {
    var p = CGPoint.zero, s = CGSize.zero
    if let v = attribute(e, kAXPositionAttribute) { AXValueGetValue(v as! AXValue, .cgPoint, &p) }
    if let v = attribute(e, kAXSizeAttribute) { AXValueGetValue(v as! AXValue, .cgSize, &s) }
    return CGRect(origin: p, size: s)
}
func tree(_ e: AXUIElement, _ depth: Int, _ limit: Int, _ left: inout Int) {
    if left <= 0 { return }
    left -= 1
    let f = frame(e)
    let role = attribute(e, kAXRoleAttribute) as? String ?? "?"
    let title = attribute(e, kAXTitleAttribute) as? String ?? ""
    let about = attribute(e, kAXDescriptionAttribute) as? String ?? ""
    print(String(repeating: "  ", count: depth) + role, "[\(title.prefix(40))]", "[\(about.prefix(40))]",
          "\(Int(f.minX)),\(Int(f.minY)) \(Int(f.width))x\(Int(f.height))")
    if depth < limit { for c in (attribute(e, kAXChildrenAttribute) as? [AXUIElement]) ?? [] { tree(c, depth + 1, limit, &left) } }
}
func text(_ e: AXUIElement, _ n: String) -> String { (attribute(e, n) as? String) ?? "" }
func children(_ e: AXUIElement) -> [AXUIElement] { (attribute(e, kAXChildrenAttribute) as? [AXUIElement]) ?? [] }
func names(_ e: AXUIElement) -> [String] { [text(e, kAXTitleAttribute), text(e, kAXDescriptionAttribute), text(e, kAXValueAttribute)] }
/// The first element below `e` that has `name` as its title, description or value.
func find(_ e: AXUIElement, _ name: String, _ role: String?, _ left: inout Int) -> AXUIElement? {
    if left <= 0 { return nil }
    left -= 1
    let hit = name.hasSuffix("*") ? names(e).contains { $0.hasPrefix(name.dropLast()) } : names(e).contains(name)
    if hit, role == nil || text(e, kAXRoleAttribute) == role { return e }
    for c in children(e) { if let hit = find(c, name, role, &left) { return hit } }
    return nil
}
func menuBar(_ pid: pid_t) -> AXUIElement? {
    guard let bar = attribute(AXUIElementCreateApplication(pid), kAXMenuBarAttribute) else { return nil }
    return (bar as! AXUIElement)
}
/// A menu as lists of what each item says.
func menu(_ e: AXUIElement) -> [[String: Any]] {
    children(e).map { item in
        var d: [String: Any] = ["title": text(item, kAXTitleAttribute), "on": (attribute(item, kAXEnabledAttribute) as? Bool) ?? false]
        let key = text(item, "AXMenuItemCmdChar"), mark = text(item, "AXMenuItemMarkChar")
        if !key.isEmpty { d["key"] = key }
        if let m = attribute(item, "AXMenuItemCmdModifiers") as? Int, !key.isEmpty { d["held"] = m }
        if let v = attribute(item, "AXMenuItemCmdVirtualKey") as? Int { d["code"] = v }
        if let g = attribute(item, "AXMenuItemCmdGlyph") as? Int { d["glyph"] = g }
        if !mark.isEmpty { d["mark"] = mark }
        if text(item, kAXIdentifierAttribute) != "" { d["id"] = text(item, kAXIdentifierAttribute) }
        if let below = children(item).first { d["items"] = menu(below) }
        return d
    }
}
func json(_ v: Any) { print(String(data: try! JSONSerialization.data(withJSONObject: v, options: [.prettyPrinted, .sortedKeys]), encoding: .utf8)!) }
/// The item at the end of a path of titles.
func item(_ start: AXUIElement, _ path: ArraySlice<String>) -> AXUIElement? {
    var at = start
    for title in path {
        let below = text(at, kAXRoleAttribute) == kAXMenuBarRole || text(at, kAXRoleAttribute) == kAXMenuRole ? children(at) : children(at).flatMap(children)
        guard let hit = below.first(where: { text($0, kAXTitleAttribute) == title }) else { print("no item", title, "among", below.map { text($0, kAXTitleAttribute) }); return nil }
        at = hit
    }
    return at
}
func dockItem(_ name: String) -> AXUIElement? {
    guard let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first else { return nil }
    let app = AXUIElementCreateApplication(dock.processIdentifier)
    return children(app).flatMap(children).first { text($0, kAXTitleAttribute) == name }
}
let flags: [String: CGEventFlags] = ["cmd": .maskCommand, "shift": .maskShift, "alt": .maskAlternate, "ctrl": .maskControl]
switch a[1] {
case "menu": // menu PID [TITLE...]: what the menu bar, or one menu, has
    guard let bar = menuBar(pid_t(a[2])!) else { print("no menu bar"); exit(1) }
    if a.count == 3 { json(menu(bar)) } else if let m = item(bar, a[3...]) { json(children(m).first.map(menu) ?? []) }
case "open": // open PID TITLE...: open a menu and leave it open
    guard let bar = menuBar(pid_t(a[2])!), let m = item(bar, a[3...]) else { exit(1) }
    print("opened", AXUIElementPerformAction(m, kAXPressAction as CFString).rawValue)
case "choose": // choose PID TITLE...: as a person does with VoiceOver
    guard let bar = menuBar(pid_t(a[2])!), let m = item(bar, a[3...]) else { exit(1) }
    print("chose", AXUIElementPerformAction(m, kAXPressAction as CFString).rawValue)
case "cancel": // cancel PID TITLE: close an open menu
    guard let bar = menuBar(pid_t(a[2])!), let m = item(bar, a[3...]), let below = children(m).first else { exit(1) }
    print("closed", AXUIElementPerformAction(below, kAXCancelAction as CFString).rawValue)
case "dock": // dock NAME: open the menu of an icon in the Dock and say what it has
    guard let icon = dockItem(a[2]) else { print("no icon"); exit(1) }
    print("shown", AXUIElementPerformAction(icon, kAXShowMenuAction as CFString).rawValue)
    usleep(700_000)
    if let m = children(icon).first { json(menu(m)) } else { print("no menu") }
case "dockchoose": // dockchoose NAME TITLE, once its menu is open
    guard let icon = dockItem(a[2]), let m = children(icon).first, let i = children(m).first(where: { text($0, kAXTitleAttribute) == a[3] }) else { print("no item"); exit(1) }
    print("chose", AXUIElementPerformAction(i, kAXPressAction as CFString).rawValue)
case "find": // find PID NAME [ROLE]
    var left = 4000
    for w in windows(pid_t(a[2])!) { if let e = find(w, a[3], a.count > 4 ? a[4] : nil, &left) { print(text(e, kAXRoleAttribute), frame(e), names(e)); exit(0) } }
    print("not found"); exit(1)
case "state": // state PID NAME [ROLE]: whether a switch is on, 1 or 0
    var left = 4000
    for w in windows(pid_t(a[2])!) {
        if let e = find(w, a[3], a.count > 4 ? a[4] : kAXCheckBoxRole, &left) { print((attribute(e, kAXValueAttribute) as? NSNumber)?.intValue ?? -1); exit(0) }
    }
    print("not found"); exit(1)
case "use": // use PID NAME [ROLE]: press a control by its name
    var left = 4000
    for w in windows(pid_t(a[2])!) { if let e = find(w, a[3], a.count > 4 ? a[4] : nil, &left) { print("used", AXUIElementPerformAction(e, kAXPressAction as CFString).rawValue, frame(e)); exit(0) } }
    print("not found"); exit(1)
case "radios": // radios PID: every tab and radio button, and whether it is the chosen one
    var left = 4000
    func walk(_ e: AXUIElement) {
        if left <= 0 { return }
        left -= 1
        if text(e, kAXRoleAttribute) == kAXRadioButtonRole {
            let value = (attribute(e, kAXValueAttribute) as? NSNumber)?.intValue ?? -1, chosen = (attribute(e, kAXSelectedAttribute) as? Bool) ?? false
            print(value == 1 || chosen ? "*" : " ", text(e, kAXTitleAttribute) + text(e, kAXDescriptionAttribute), frame(e))
        }
        for c in children(e) { walk(c) }
    }
    for w in windows(pid_t(a[2])!) { walk(w) }
case "bright": // bright FILE X Y W H: how light a part of a picture is, 0 to 255
    let r = NSBitmapImageRep(data: try! Data(contentsOf: URL(fileURLWithPath: a[2])))!
    var sum = 0.0, n = 0.0
    for y in stride(from: Int(num(4)), to: Int(num(4) + num(6)), by: 4) {
        for x in stride(from: Int(num(3)), to: Int(num(3) + num(5)), by: 4) {
            guard let c = r.colorAt(x: x, y: y)?.usingColorSpace(.deviceRGB) else { continue }
            sum += Double(c.redComponent + c.greenComponent + c.blueComponent) / 3; n += 1
        }
    }
    print(Int(255 * sum / max(n, 1)))
case "focused": // what has the keys
    let app = AXUIElementCreateApplication(pid_t(a[2])!)
    guard let e = attribute(app, kAXFocusedUIElementAttribute) else { print("nothing"); break }
    let f = e as! AXUIElement
    print(text(f, kAXRoleAttribute), frame(f), names(f))
case "flagkey": // flagkey CODE cmd...: a press whose modifiers only the event tells, as other programs send it
    for down in [true, false] {
        let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(Int(a[2])!), keyDown: down)!
        e.flags = CGEventFlags(a.dropFirst(3).compactMap { flags[$0] }); e.post(tap: .cghidEventTap); usleep(40_000)
    }
case "keydown", "keyup": // keydown CODE [held...]: one half of a press
    let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(Int(a[2])!), keyDown: a[1] == "keydown")!
    e.flags = CGEventFlags(a.dropFirst(3).compactMap { flags[$0] }); e.post(tap: .cghidEventTap); usleep(40_000)
case "held": // held cmd on|off: the modifier key itself goes down or up
    let codes = ["cmd": 55, "shift": 56, "alt": 58, "ctrl": 59]
    let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(codes[a[2]]!), keyDown: a[3] == "on")!
    e.type = .flagsChanged; e.flags = a[3] == "on" ? flags[a[2]]! : []
    e.post(tap: .cghidEventTap); usleep(40_000)
case "type": // type TEXT
    for c in a[2] {
        for down in [true, false] {
            let e = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: down)!
            var u = Array(String(c).utf16); e.keyboardSetUnicodeString(stringLength: u.count, unicodeString: &u)
            e.flags = []; e.post(tap: .cghidEventTap); usleep(12_000)
        }
    }
case "layout": // layout ID: switch the keyboard's layout
    let all = TISCreateInputSourceList([kTISPropertyInputSourceID: a[2]] as CFDictionary, true).takeRetainedValue() as! [TISInputSource]
    guard let s = all.first else { print("no layout"); exit(1) }
    print("layout", TISEnableInputSource(s), TISSelectInputSource(s)); usleep(400_000)
case "sources": // sources [WORD]: the machine's input sources whose name has the word
    func about(_ s: TISInputSource, _ key: CFString) -> AnyObject? {
        guard let p = TISGetInputSourceProperty(s, key) else { return nil }
        return Unmanaged<AnyObject>.fromOpaque(p).takeUnretainedValue()
    }
    let every = TISCreateInputSourceList(nil, true).takeRetainedValue() as! [TISInputSource]
    for s in every {
        let id = about(s, kTISPropertyInputSourceID) as? String ?? "?"
        if a.count > 2, !id.lowercased().contains(a[2].lowercased()) { continue }
        print(id, about(s, kTISPropertyInputSourceType) as? String ?? "?",
              "enabled", (about(s, kTISPropertyInputSourceIsEnabled) as? Bool) ?? false,
              "selectable", (about(s, kTISPropertyInputSourceIsSelectCapable) as? Bool) ?? false)
    }
case "source": // the input source in use
    let now = TISCopyCurrentKeyboardInputSource().takeRetainedValue()
    if let p = TISGetInputSourceProperty(now, kTISPropertyInputSourceID) { print(Unmanaged<CFString>.fromOpaque(p).takeUnretainedValue()) }
case "codes", "fast": // codes TEXT: the keys themselves, which an input method reads, and not the letters. fast: without a wait
    let codes: [Character: Int] = ["a": kVK_ANSI_A, "b": kVK_ANSI_B, "c": kVK_ANSI_C, "d": kVK_ANSI_D, "e": kVK_ANSI_E, "f": kVK_ANSI_F, "g": kVK_ANSI_G,
        "h": kVK_ANSI_H, "i": kVK_ANSI_I, "j": kVK_ANSI_J, "k": kVK_ANSI_K, "l": kVK_ANSI_L, "m": kVK_ANSI_M, "n": kVK_ANSI_N, "o": kVK_ANSI_O,
        "p": kVK_ANSI_P, "q": kVK_ANSI_Q, "r": kVK_ANSI_R, "s": kVK_ANSI_S, "t": kVK_ANSI_T, "u": kVK_ANSI_U, "v": kVK_ANSI_V, "w": kVK_ANSI_W,
        "x": kVK_ANSI_X, "y": kVK_ANSI_Y, "z": kVK_ANSI_Z, " ": kVK_Space, ",": kVK_ANSI_Comma, ".": kVK_ANSI_Period, "/": kVK_ANSI_Slash, "\\": kVK_ANSI_Backslash,
        ";": kVK_ANSI_Semicolon, "'": kVK_ANSI_Quote, "1": kVK_ANSI_1, "2": kVK_ANSI_2, "8": kVK_ANSI_8, "<": kVK_Delete, "\n": kVK_Return]
    if a[1] == "fast" { usleep(300_000) }
    for c in a[2] {
        for down in [true, false] {
            let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(codes[c]!), keyDown: down)!
            e.flags = []; e.post(tap: .cghidEventTap); if a[1] == "codes" { usleep(35_000) }
        }
    }
    if a[1] == "fast" { usleep(1_500_000) } // events of a program that is gone get lost
case "sweep": // sweep [shift alt ctrl]: every key of a keyboard that types something, with the modifiers held
    for code in Array(0...50) + [65, 67, 69, 75, 78, 81] + Array(82...92) where ![36, 48, 49].contains(code) {
        for down in [true, false] {
            let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(code), keyDown: down)!
            e.flags = CGEventFlags(a.dropFirst(2).compactMap { flags[$0] }); e.post(tap: .cghidEventTap); usleep(9_000)
        }
    }
    usleep(400_000)
case "frontmost":
    print(NSWorkspace.shared.frontmostApplication?.localizedName ?? "none")
case "move": post(.mouseMoved, CGPoint(x: num(2), y: num(3)))
case "click", "rclick":
    let p = CGPoint(x: num(2), y: num(3)); let right = a[1] == "rclick"
    post(.mouseMoved, p)
    post(right ? .rightMouseDown : .leftMouseDown, p, right ? .right : .left)
    post(right ? .rightMouseUp : .leftMouseUp, p, right ? .right : .left)
case "drag":
    let from = CGPoint(x: num(2), y: num(3)), to = CGPoint(x: num(4), y: num(5))
    post(.mouseMoved, from); post(.leftMouseDown, from)
    for i in 1...12 { let t = Double(i) / 12; post(.leftMouseDragged, CGPoint(x: from.x + (to.x - from.x) * t, y: from.y + (to.y - from.y) * t)) }
    if a.count < 7 { post(.leftMouseUp, to) }
case "up": post(.leftMouseUp, CGPoint(x: num(2), y: num(3)))
case "pull", "rpull": // pull X Y X2 Y2: press, wait for what opens, go on to the second point with the button down, let go
    let right = a[1] == "rpull", from = CGPoint(x: num(2), y: num(3)), to = CGPoint(x: num(4), y: num(5))
    post(.mouseMoved, from); post(right ? .rightMouseDown : .leftMouseDown, from, right ? .right : .left)
    usleep(600_000)
    for i in 1...12 { let t = Double(i) / 12; post(right ? .rightMouseDragged : .leftMouseDragged, CGPoint(x: from.x + (to.x - from.x) * t, y: from.y + (to.y - from.y) * t), right ? .right : .left) }
    usleep(250_000)
    post(right ? .rightMouseUp : .leftMouseUp, to, right ? .right : .left)
case "opens": // opens PID X Y [right]: how long after a press a menu's window stands on the screen
    let p = CGPoint(x: num(3), y: num(4)), right = a.count > 5
    post(.mouseMoved, p); usleep(200_000)
    CGEvent(mouseEventSource: nil, mouseType: right ? .rightMouseDown : .leftMouseDown, mouseCursorPosition: p, mouseButton: right ? .right : .left)!.post(tap: .cghidEventTap)
    let start = DispatchTime.now().uptimeNanoseconds
    var took = -1.0
    while DispatchTime.now().uptimeNanoseconds - start < 3_000_000_000 {
        let all = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? []
        if all.contains(where: { ($0[kCGWindowOwnerPID as String] as? Int) == Int(a[2])! && ($0[kCGWindowLayer as String] as? Int) == 101 }) { took = Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6; break }
        usleep(2_000)
    }
    post(right ? .rightMouseUp : .leftMouseUp, p, right ? .right : .left)
    print(Int(took), "ms")
case "cclick": // cclick X Y: a click with Control held, as a one-button mouse's right click
    let p = CGPoint(x: num(2), y: num(3))
    func control(_ on: Bool) {
        let e = CGEvent(keyboardEventSource: nil, virtualKey: 59, keyDown: on)!
        e.type = .flagsChanged; e.flags = on ? .maskControl : []; e.post(tap: .cghidEventTap); usleep(40_000)
    }
    post(.mouseMoved, p); control(true)
    for t in [CGEventType.leftMouseDown, .leftMouseUp] {
        let e = CGEvent(mouseEventSource: nil, mouseType: t, mouseCursorPosition: p, mouseButton: .left)!
        e.flags = .maskControl; e.post(tap: .cghidEventTap); usleep(60_000)
    }
    control(false)
case "layers": // layers PID: each window's layer and frame, the front one first
    for i in (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? [] where (i[kCGWindowOwnerPID as String] as? Int) == Int(a[2])! {
        let b = CGRect(dictionaryRepresentation: i[kCGWindowBounds as String] as! CFDictionary)!
        print(i[kCGWindowLayer as String] ?? "", b.minX, b.minY, b.width, b.height)
    }
case "menuat": // menuat PID X Y: the open menu at a point, with each item's place
    func under(_ from: AXUIElement) -> AXUIElement? {
        var hit: AXUIElement?
        return AXUIElementCopyElementAtPosition(from, Float(num(3)), Float(num(4)), &hit) == .success ? hit : nil
    }
    func menuOf(_ start: AXUIElement?) -> AXUIElement? {
        guard var here = start else { return nil }
        while text(here, kAXRoleAttribute) != kAXMenuRole {
            guard let p = attribute(here, kAXParentAttribute) else { return nil }
            here = p as! AXUIElement
        }
        return here
    }
    // Asked about the app alone, macOS 26 names the control under a button's menu.
    let one = AXUIElementCreateApplication(pid_t(a[2])!)
    let first = under(one)
    var found = menuOf(first) ?? menuOf(under(AXUIElementCreateSystemWide()))
    if found == nil, let keys = attribute(one, kAXFocusedUIElementAttribute) { found = menuOf((keys as! AXUIElement)) }
    if found == nil { found = children(one).first(where: { text($0, kAXRoleAttribute) == kAXMenuRole }) }
    guard let at = found else { print("no menu but", first.map { text($0, kAXRoleAttribute) } ?? "nothing"); exit(1) }
    json(children(at).map { i -> [String: Any] in
        let f = frame(i)
        return ["title": text(i, kAXTitleAttribute), "on": (attribute(i, kAXEnabledAttribute) as? Bool) ?? false, "mark": text(i, "AXMenuItemMarkChar"),
                "lit": (attribute(i, kAXSelectedAttribute) as? Bool) ?? false, "more": !children(i).isEmpty, "key": text(i, "AXMenuItemCmdChar"),
                "x": f.midX, "y": f.midY, "w": f.width, "h": f.height]
    })
case "sheet": // sheet PID: what a dialog on one of the app's windows says and has
    for w in windows(pid_t(a[2])!) {
        for s in children(w) where text(s, kAXRoleAttribute) == kAXSheetRole {
            let main = attribute(s, kAXDefaultButtonAttribute), cancel = attribute(s, kAXCancelButtonAttribute)
            var parts: [[String: Any]] = []
            func walk(_ e: AXUIElement) {
                let role = text(e, kAXRoleAttribute), f = frame(e)
                if role == kAXStaticTextRole { parts.append(["text": text(e, kAXValueAttribute), "x": f.midX, "y": f.midY]) }
                if role == kAXButtonRole {
                    parts.append(["button": text(e, kAXTitleAttribute), "on": (attribute(e, kAXEnabledAttribute) as? Bool) ?? false, "default": main != nil && CFEqual(main!, e),
                                  "cancel": cancel != nil && CFEqual(cancel!, e), "x": f.midX, "y": f.midY, "w": f.width, "h": f.height])
                }
                if role == kAXImageRole { parts.append(["image": "\(Int(f.width))x\(Int(f.height))"]) }
                for c in children(e) { walk(c) }
            }
            walk(s)
            let f = frame(s)
            json(["window": text(w, kAXTitleAttribute), "frame": [f.minX, f.minY, f.width, f.height], "parts": parts] as [String: Any]); exit(0)
        }
    }
    print("no sheet"); exit(1)
case "scroll":
    post(.mouseMoved, CGPoint(x: num(2), y: num(3)))
    for _ in 0..<(a.count > 5 ? Int(a[5])! : 1) {
        CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: Int32(a[4])!, wheel2: 0, wheel3: 0)!.post(tap: .cghidEventTap)
        usleep(16_000)
    }
case "key": // key CODE [cmd shift alt ctrl]: the modifier keys go down first and up last, as on a keyboard
    let codes = ["cmd": 55, "shift": 56, "alt": 58, "ctrl": 59]
    let held = a.dropFirst(3).filter { codes[$0] != nil }
    var down: CGEventFlags = []
    func modifier(_ name: String, _ on: Bool) {
        let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(codes[name]!), keyDown: on)!
        if on { down.insert(flags[name]!) } else { down.remove(flags[name]!) }
        e.type = .flagsChanged; e.flags = down; e.post(tap: .cghidEventTap); usleep(15_000)
    }
    for name in held { modifier(name, true) }
    for press in [true, false] {
        let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(Int(a[2])!), keyDown: press)!
        e.flags = down; e.post(tap: .cghidEventTap); usleep(40_000)
    }
    for name in held.reversed() { modifier(name, false) }
case "hold": // hold CODE SECONDS [cmd...]: a key that stays down and repeats, as on a keyboard
    let codes = ["cmd": 55, "shift": 56, "alt": 58, "ctrl": 59], held = a.dropFirst(4).filter { codes[$0] != nil }
    var down: CGEventFlags = []
    func modifier(_ name: String, _ on: Bool) {
        let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(codes[name]!), keyDown: on)!
        if on { down.insert(flags[name]!) } else { down.remove(flags[name]!) }
        e.type = .flagsChanged; e.flags = down; e.post(tap: .cghidEventTap); usleep(15_000)
    }
    for name in held { modifier(name, true) }
    let end = Date().addingTimeInterval(num(3))
    var first = true
    while first || Date() < end {
        let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(Int(a[2])!), keyDown: true)!
        e.flags = down; e.setIntegerValueField(.keyboardEventAutorepeat, value: first ? 0 : 1); e.post(tap: .cghidEventTap)
        usleep(first ? 400_000 : 80_000); first = false
    }
    let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(Int(a[2])!), keyDown: false)!
    e.flags = down; e.post(tap: .cghidEventTap); usleep(40_000)
    for name in held.reversed() { modifier(name, false) }
case "screen": print(NSScreen.main!.frame.width, NSScreen.main!.frame.height)
case "cursor":
    let app = NSApplication.shared; _ = app
    guard let c = NSCursor.currentSystem else { print("none"); break }
    func same(_ o: NSCursor) -> Bool { o.image.tiffRepresentation == c.image.tiffRepresentation && o.hotSpot == c.hotSpot }
    let names: [(String, NSCursor)] = [("arrow", .arrow), ("iBeam", .iBeam), ("pointingHand", .pointingHand), ("resizeLeftRight", .resizeLeftRight), ("resizeLeft", .resizeLeft), ("resizeRight", .resizeRight)]
    print(names.first { same($0.1) }?.0 ?? "other", c.image.size, c.hotSpot)
case "place":
    guard let w = windows(pid_t(a[2])!).first else { print("no window"); exit(1) }
    var p = CGPoint(x: num(3), y: num(4)), s = CGSize(width: num(5), height: num(6))
    AXUIElementSetAttributeValue(w, kAXPositionAttribute as CFString, AXValueCreate(.cgPoint, &p)!)
    AXUIElementSetAttributeValue(w, kAXSizeAttribute as CFString, AXValueCreate(.cgSize, &s)!)
    AXUIElementSetAttributeValue(w, kAXPositionAttribute as CFString, AXValueCreate(.cgPoint, &p)!)
    print(frame(w))
case "front":
    NSRunningApplication(processIdentifier: pid_t(a[2])!)?.activate(options: [.activateAllWindows])
    usleep(300_000)
case "press": // press PID SUBROLE, such as AXCloseButton
    guard let w = windows(pid_t(a[2])!).first else { print("no window"); exit(1) }
    for c in (attribute(w, kAXChildrenAttribute) as? [AXUIElement]) ?? [] where attribute(c, kAXSubroleAttribute) as? String == a[3] {
        print("pressed", AXUIElementPerformAction(c, kAXPressAction as CFString).rawValue)
    }
case "closemain": // closemain PID: close the largest window, whichever is in front
    guard let w = windows(pid_t(a[2])!).max(by: { frame($0).width * frame($0).height < frame($1).width * frame($1).height }) else { print("no window"); exit(1) }
    for c in children(w) where text(c, kAXSubroleAttribute) == "AXCloseButton" { print("pressed", AXUIElementPerformAction(c, kAXPressAction as CFString).rawValue, frame(w)) }
case "fullscreen":
    guard let w = windows(pid_t(a[2])!).first else { print("no window"); exit(1) }
    print(AXUIElementSetAttributeValue(w, "AXFullScreen" as CFString, (a[3] == "on") as CFBoolean).rawValue)
case "tree":
    var left = 900
    for w in windows(pid_t(a[2])!) { tree(w, 0, Int(a[3])!, &left) }
case "windows":
    for i in (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? []
    where a.count < 3 || (i[kCGWindowOwnerPID as String] as? Int) == Int(a[2])! {
        print(i[kCGWindowOwnerName as String] ?? "", i[kCGWindowNumber as String] ?? "", i[kCGWindowLayer as String] ?? "", i[kCGWindowBounds as String] ?? "", i[kCGWindowAlpha as String] ?? "")
    }
case "wall":
    let app = NSApplication.shared; _ = app
    for s in NSScreen.screens { try! NSWorkspace.shared.setDesktopImageURL(URL(fileURLWithPath: a[2]), for: s, options: [.imageScaling: NSImageScaling.scaleAxesIndependently.rawValue, .allowClipping: true]) }
case "fields": // fields FILE W H: a picture of upright color fields
    let w = Int(num(3)), h = Int(num(4))
    let r = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState(); NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: r)
    for (i, c) in [NSColor.systemBlue, .systemOrange, .systemPurple, .systemGreen, .systemPink, .systemTeal, .systemYellow, .systemRed].enumerated() {
        c.setFill(); NSRect(x: i * w / 8, y: 0, width: w / 8 + 1, height: h).fill()
    }
    NSGraphicsContext.restoreGraphicsState()
    try! r.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: a[2]))
case "facts":
    let w = NSWorkspace.shared
    print("screen", NSScreen.main!.frame, NSScreen.main!.visibleFrame, "scale", NSScreen.main!.backingScaleFactor)
    print("reduceTransparency", w.accessibilityDisplayShouldReduceTransparency, "increaseContrast", w.accessibilityDisplayShouldIncreaseContrast, "reduceMotion", w.accessibilityDisplayShouldReduceMotion)
    print("scroller", NSScroller.preferredScrollerStyle.rawValue)
case "quit": // quit PID REASON: the event a log out (rlgo), a restart (rrst) or a shutdown (rsdn) sends to each app
    let code = { (s: String) in s.utf8.reduce(OSType(0)) { $0 << 8 | OSType($1) } }
    let event = NSAppleEventDescriptor(eventClass: code("aevt"), eventID: code("quit"), targetDescriptor: NSAppleEventDescriptor(processIdentifier: pid_t(a[2])!),
                                       returnID: AEReturnID(kAutoGenerateReturnID), transactionID: AETransactionID(kAnyTransactionID))
    event.setAttribute(NSAppleEventDescriptor(enumCode: code(a[3])), forKeyword: code("why?"))
    do { print("answer", try event.sendEvent(options: .waitForReply, timeout: 4)) } catch { print("not sent", error.localizedDescription, (error as NSError).code) }
case "colors": // colors: what AppKit gives a program that starts now
    let hex = { (c: NSColor) -> String in let s = c.usingColorSpace(.sRGB)!; return String(format: "#%02x%02x%02x/%.2f", Int(s.redComponent * 255), Int(s.greenComponent * 255), Int(s.blueComponent * 255), s.alphaComponent) }
    print(NSApplication.shared.effectiveAppearance.name.rawValue, "separator", hex(.separatorColor), "label", hex(.labelColor), "secondary", hex(.secondaryLabelColor))
case "announce": // a notification between apps, such as the accent's change
    DistributedNotificationCenter.default().postNotificationName(.init(a[2]), object: nil, userInfo: nil, deliverImmediately: true)
    usleep(200_000)
default: print("unknown", a[1]); exit(2)
}
