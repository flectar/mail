import AppKit
// Whether a name with a side and the one with a direction show the same drawing, and how the second turns.
let pairs = [("arrow.left", "arrow.backward"), ("chevron.left", "chevron.backward"), ("chevron.right", "chevron.forward"),
             ("arrowshape.turn.up.left", "arrowshape.turn.up.backward"), ("arrowshape.turn.up.left.2", "arrowshape.turn.up.backward.2"),
             ("arrowshape.turn.up.right", "arrowshape.turn.up.forward"), ("sidebar.left", "sidebar.leading")]
func drawn(_ name: String, _ way: NSUserInterfaceLayoutDirection, _ points: CGFloat, _ n: Int) -> [UInt8] {
    let i = NSImage(systemSymbolName: name, accessibilityDescription: nil)!.withSymbolConfiguration(.init(pointSize: points, weight: .regular, scale: .medium))!
    var data = [UInt8](repeating: 0, count: n * n * 4)
    let c = CGContext(data: &data, width: n, height: n, bitsPerComponent: 8, bytesPerRow: n * 4, space: CGColorSpaceCreateDeviceRGB(),
                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    let g = NSGraphicsContext(cgContext: c, flipped: false)
    NSGraphicsContext.saveGraphicsState(); NSGraphicsContext.current = g
    i.draw(in: NSRect(x: ((CGFloat(n) - i.size.width) / 2).rounded(), y: ((CGFloat(n) - i.size.height) / 2).rounded(), width: i.size.width, height: i.size.height),
           from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: false, hints: [.userInterfaceLayoutDirection: NSNumber(value: way.rawValue)])
    g.flushGraphics(); NSGraphicsContext.restoreGraphicsState()
    return (0..<(n * n)).map { data[$0 * 4 + 3] }
}
func turnedAround(_ p: [UInt8], _ n: Int) -> [UInt8] { var q = p; for y in 0..<n { for x in 0..<n { q[y * n + x] = p[y * n + n - 1 - x] } }; return q }
_ = NSApplication.shared
print("PROBE macOS", ProcessInfo.processInfo.operatingSystemVersionString)
for (side, way) in pairs { for (points, n) in [(CGFloat(48), 96), (CGFloat(13), 24), (CGFloat(16), 24)] {
    let a = drawn(side, .leftToRight, points, n), b = drawn(way, .leftToRight, points, n), r = drawn(way, .rightToLeft, points, n)
    let size = NSImage(systemSymbolName: way, accessibilityDescription: nil)!.withSymbolConfiguration(.init(pointSize: points, weight: .regular, scale: .medium))!.size
    print("PROBE pair \(side) \(way) at \(points) of \(size): from the left \(zip(a, b).filter { $0 != $1 }.count) pixels differ, turned \(zip(turnedAround(b, n), r).filter { abs(Int($0) - Int($1)) > 24 }.count) differ from the reflection, which has \(zip(turnedAround(b, n), b).filter { abs(Int($0) - Int($1)) > 24 }.count) of its own")
} }
