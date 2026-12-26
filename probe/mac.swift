import AppKit
// Prints for each symbol how AppKit draws it, by the direction it's asked for.
let app = NSApplication.shared
let N = 96
typealias Pixels = [UInt8]
func canvas(_ draw: () -> Void) -> Pixels {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: N, pixelsHigh: N, bitsPerSample: 8, samplesPerPixel: 4,
        hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: N * 4, bitsPerPixel: 32)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    draw()
    NSGraphicsContext.current!.flushGraphics()
    NSGraphicsContext.restoreGraphicsState()
    var alpha = Pixels(repeating: 0, count: N * N)
    let data = rep.bitmapData!
    for i in 0..<(N * N) { alpha[i] = data[i * 4 + 3] }
    return alpha
}
func mirrored(_ p: Pixels) -> Pixels {
    var q = p
    for y in 0..<N { for x in 0..<N { q[y * N + x] = p[y * N + N - 1 - x] } }
    return q
}
func far(_ a: Pixels, _ b: Pixels) -> Int { var n = 0; for i in a.indices where abs(Int(a[i]) - Int(b[i])) > 60 { n += 1 }; return n }
func like(_ p: Pixels, _ ltr: Pixels) -> String {
    let same = far(p, ltr), turned = far(p, mirrored(ltr)), itself = far(ltr, mirrored(ltr))
    if itself < 12 { return same < 12 ? "same (even)" : "other" }
    if same < 12 { return "same" }
    if turned < itself / 4 { return "MIRRORED" }
    return "OTHER(\(same),\(turned),\(itself))"
}
func image(_ name: String) -> NSImage? {
    NSImage(systemSymbolName: name, accessibilityDescription: nil)?
        .withSymbolConfiguration(.init(pointSize: 48, weight: .regular, scale: .medium))
}
func drawn(_ i: NSImage, _ way: NSUserInterfaceLayoutDirection?) -> Pixels {
    canvas {
        let s = i.size
        let r = NSRect(x: (CGFloat(N) - s.width) / 2, y: (CGFloat(N) - s.height) / 2, width: s.width, height: s.height)
        if let way {
            i.draw(in: r, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: false,
                   hints: [.userInterfaceLayoutDirection: NSNumber(value: way.rawValue)])
        } else {
            i.draw(in: r, from: .zero, operation: .sourceOver, fraction: 1)
        }
    }
}
func viewed(_ i: NSImage, _ way: NSUserInterfaceLayoutDirection) -> Pixels {
    let v = NSImageView(frame: NSRect(x: 0, y: 0, width: N, height: N))
    v.image = i; v.imageScaling = .scaleNone; v.userInterfaceLayoutDirection = way; v.contentTintColor = .black
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: N, pixelsHigh: N, bitsPerSample: 8, samplesPerPixel: 4,
        hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: N * 4, bitsPerPixel: 32)!
    v.cacheDisplay(in: v.bounds, to: rep)
    var alpha = Pixels(repeating: 0, count: N * N)
    for i in 0..<(N * N) { alpha[i] = rep.bitmapData![i * 4 + 3] }
    return alpha
}
print("the app goes from right to left:", app.userInterfaceLayoutDirection == .rightToLeft)
for name in try! String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8).split(separator: "\n").map(String.init) {
    guard let i = image(name) else { print("\(name)\tNOT HERE"); continue }
    let ltr = drawn(i, .leftToRight)
    print([name, "plain " + like(drawn(i, nil), ltr), "rtl hint " + like(drawn(i, .rightToLeft), ltr),
           "ltr view " + like(viewed(i, .leftToRight), ltr), "rtl view " + like(viewed(i, .rightToLeft), ltr)].joined(separator: "\t"))
}
