// dock.swift: what the Dock, the menu bar and the system say of an app.
import Cocoa
let a = CommandLine.arguments
func attribute(_ e: AXUIElement, _ n: String) -> AnyObject? { var v: AnyObject?; return AXUIElementCopyAttributeValue(e, n as CFString, &v) == .success ? v : nil }
func children(_ e: AXUIElement) -> [AXUIElement] { (attribute(e, kAXChildrenAttribute) as? [AXUIElement]) ?? [] }
func text(_ e: AXUIElement, _ n: String) -> String { (attribute(e, n) as? String) ?? "" }
func frame(_ e: AXUIElement) -> CGRect {
    var p = CGPoint.zero, s = CGSize.zero
    if let v = attribute(e, kAXPositionAttribute) { AXValueGetValue(v as! AXValue, .cgPoint, &p) }
    if let v = attribute(e, kAXSizeAttribute) { AXValueGetValue(v as! AXValue, .cgSize, &s) }
    return CGRect(origin: p, size: s)
}
let id = "com.flectar.mail"
func turn(_ s: Double) { RunLoop.main.run(until: Date().addingTimeInterval(s)) }
func icon() -> AXUIElement? {
    guard let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first else { return nil }
    return children(AXUIElementCreateApplication(dock.processIdentifier)).flatMap(children).first { text($0, kAXTitleAttribute) == "Flectar Mail" }
}
func policy(_ one: NSRunningApplication?) -> String {
    guard let one else { return "not running" }
    return ["regular", "accessory", "prohibited"][one.activationPolicy.rawValue]
}
switch a[1] {
case "state":
    let one = NSRunningApplication.runningApplications(withBundleIdentifier: id).first
    let i = icon()
    print("policy", policy(one), "| Dock icon", i == nil ? "no" : "yes", "| count", i.map { text($0, "AXStatusLabel") } ?? "-",
          "| in front:", NSWorkspace.shared.frontmostApplication?.localizedName ?? "none",
          "| menu bar of:", NSWorkspace.shared.menuBarOwningApplication?.localizedName ?? "none", "| active", one?.isActive ?? false)
case "policy":
    print("policy", policy(NSRunningApplication.runningApplications(withBundleIdentifier: id).first))
case "dock": // every item of the Dock
    guard let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first else { print("no Dock runs"); exit(1) }
    func walk(_ e: AXUIElement, _ depth: Int) {
        print(String(repeating: " ", count: depth) + text(e, kAXRoleAttribute), text(e, kAXSubroleAttribute), "[" + text(e, kAXTitleAttribute) + "|" + text(e, "AXStatusLabel") + "]", frame(e))
        if depth < 3 { for c in children(e) { walk(c, depth + 1) } }
    }
    walk(AXUIElementCreateApplication(dock.processIdentifier), 0)
case "icon": // the middle of the Dock icon
    guard let i = icon() else { print("no icon"); exit(1) }
    print(frame(i).midX, frame(i).midY)
case "extra": // extra PID: the middle of the menu bar icon
    guard let bar = attribute(AXUIElementCreateApplication(pid_t(a[2])!), "AXExtrasMenuBar") else { print("no menu bar icon"); exit(1) }
    guard let e = children(bar as! AXUIElement).first else { print("empty"); exit(1) }
    print(frame(e).midX, frame(e).midY)
case "title": // title PID NAME: the middle of a title in the app's menu bar
    guard let bar = attribute(AXUIElementCreateApplication(pid_t(a[2])!), kAXMenuBarAttribute),
          let e = children(bar as! AXUIElement).first(where: { text($0, kAXTitleAttribute) == a[3] }) else { print("no title"); exit(1) }
    print(frame(e).midX, frame(e).midY)
case "banner": // banner: what the notifications on the screen have, and their places
    for one in NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.notificationcenterui") {
        func walk(_ e: AXUIElement, _ depth: Int) {
            var names: CFArray?; AXUIElementCopyActionNames(e, &names)
            let f = frame(e)
            print(String(repeating: " ", count: depth) + text(e, kAXRoleAttribute), text(e, kAXSubroleAttribute), "[" + text(e, kAXTitleAttribute) + "|" + text(e, kAXDescriptionAttribute) + "|" + text(e, kAXValueAttribute) + "]",
                  Int(f.midX), Int(f.midY), Int(f.width), Int(f.height), ((names as? [String]) ?? []).map { $0.replacingOccurrences(of: "\n", with: " ") })
            if depth < 14 { for c in children(e) { walk(c, depth + 1) } }
        }
        for w in (attribute(AXUIElementCreateApplication(one.processIdentifier), kAXWindowsAttribute) as? [AXUIElement]) ?? [] { walk(w, 0) }
    }
case "act": // act WORD: do what a notification offers under that name, as VoiceOver does, or press its button
    var done = false
    for one in NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.notificationcenterui") {
        func walk(_ e: AXUIElement, _ depth: Int) {
            if done { return }
            if text(e, kAXRoleAttribute) == "AXButton" || text(e, kAXRoleAttribute) == "AXMenuItem", [text(e, kAXTitleAttribute), text(e, kAXDescriptionAttribute)].contains(a[2]) {
                print("pressed", AXUIElementPerformAction(e, kAXPressAction as CFString).rawValue); done = true; return
            }
            var names: CFArray?; AXUIElementCopyActionNames(e, &names)
            for name in (names as? [String]) ?? [] where name.contains("Name:" + a[2] + "\n") || name == a[2] {
                print("did", AXUIElementPerformAction(e, name as CFString).rawValue); done = true; return
            }
            if depth < 14 { for c in children(e) { walk(c, depth + 1) } }
        }
        for w in (attribute(AXUIElementCreateApplication(one.processIdentifier), kAXWindowsAttribute) as? [AXUIElement]) ?? [] { walk(w, 0) }
    }
    if !done { print("nothing named", a[2]); exit(1) }
case "launch": // launch BUNDLE SECONDS [NAME=VALUE...]: start as at the sign-in, and say when what changes
    let how = NSWorkspace.OpenConfiguration()
    how.activates = false; how.arguments = ["--background"]
    for pair in a.dropFirst(4) { let parts = pair.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false); how.environment[String(parts[0])] = String(parts[1]) }
    let start = Date(); var last = ""
    NSWorkspace.shared.openApplication(at: URL(fileURLWithPath: a[2]), configuration: how) { _, error in if let error { print("not started", error) } }
    while Date().timeIntervalSince(start) < Double(a[3])! {
        turn(0.004)
        let one = NSRunningApplication.runningApplications(withBundleIdentifier: id).first
        let now = "\(policy(one)) | launched \(one?.isFinishedLaunching ?? false) | Dock icon \(icon() == nil ? "no" : "yes") | in front: \(NSWorkspace.shared.frontmostApplication?.localizedName ?? "none")"
        if now != last { print(Int(Date().timeIntervalSince(start) * 1000), "ms", now); last = now }
    }
default: print("unknown"); exit(2)
}
