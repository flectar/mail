import UIKit
// Prints for each symbol how UIKit draws it, by the direction it's asked for.
let N = 96
typealias Pixels = [UInt8]
func alpha(_ image: UIImage) -> Pixels {
    let c = image.cgImage!
    var data = [UInt8](repeating: 0, count: N * N * 4)
    let ctx = CGContext(data: &data, width: N, height: N, bitsPerComponent: 8, bytesPerRow: N * 4, space: CGColorSpaceCreateDeviceRGB(),
                        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.draw(c, in: CGRect(x: 0, y: 0, width: N, height: N))
    return (0..<(N * N)).map { data[$0 * 4 + 3] }
}
func canvas(_ draw: @escaping () -> Void) -> Pixels {
    let format = UIGraphicsImageRendererFormat(); format.scale = 1; format.opaque = false
    return alpha(UIGraphicsImageRenderer(size: CGSize(width: N, height: N), format: format).image { _ in draw() })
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
func traits(_ way: UITraitEnvironmentLayoutDirection) -> UITraitCollection {
    UITraitCollection { $0.layoutDirection = way; $0.displayScale = 1; $0.userInterfaceStyle = .light }
}
let size = UIImage.SymbolConfiguration(pointSize: 48, weight: .regular, scale: .medium)
func image(_ name: String, _ way: UITraitEnvironmentLayoutDirection?) -> UIImage? {
    guard let way else { return UIImage(systemName: name, withConfiguration: size) }
    return UIImage(systemName: name, withConfiguration: size.withTraitCollection(traits(way)))
}
func drawn(_ i: UIImage) -> Pixels {
    canvas {
        let s = i.size
        i.draw(in: CGRect(x: (CGFloat(N) - s.width) / 2, y: (CGFloat(N) - s.height) / 2, width: s.width, height: s.height))
    }
}
func viewed(_ i: UIImage, _ way: UISemanticContentAttribute, _ over: UITraitEnvironmentLayoutDirection? = nil) -> Pixels {
    let v = UIImageView(frame: CGRect(x: 0, y: 0, width: N, height: N))
    v.contentMode = .center; v.semanticContentAttribute = way; v.tintColor = .black; v.image = i
    if let over { v.traitOverrides.layoutDirection = over; v.updateTraitsIfNeeded() }
    v.layoutIfNeeded()
    let format = UIGraphicsImageRendererFormat(); format.scale = 1; format.opaque = false
    return alpha(UIGraphicsImageRenderer(size: v.bounds.size, format: format).image { v.layer.render(in: $0.cgContext) })
}
print("the process goes from right to left:", UITraitCollection.current.layoutDirection == .rightToLeft, UIDevice.current.systemVersion)
for name in try! String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8).split(separator: "\n").map(String.init) {
    guard let plain = image(name, nil), let left = image(name, .leftToRight), let right = image(name, .rightToLeft) else { print("\(name)\tNOT HERE"); continue }
    let ltr = drawn(left)
    var current: Pixels = []
    traits(.rightToLeft).performAsCurrent { current = drawn(plain) }
    var currentLeft: Pixels = []
    traits(.rightToLeft).performAsCurrent { currentLeft = drawn(left) }
    let flipped = plain.withHorizontallyFlippedOrientation()
    print([name, "flips \(plain.flipsForRightToLeftLayoutDirection)", "plain " + like(drawn(plain), ltr), "rtl traits " + like(drawn(right), ltr),
           "plain as rtl " + like(current, ltr), "ltr as rtl " + like(currentLeft, ltr),
           "view forced " + like(viewed(plain, .forceRightToLeft), ltr), "view rtl traits " + like(viewed(plain, .unspecified, .rightToLeft), ltr),
           "ltr image in it " + like(viewed(left, .unspecified, .rightToLeft), ltr),
           "flipped drawn " + like(drawn(flipped), ltr), "flipped in ltr view " + like(viewed(flipped, .forceLeftToRight), ltr),
           "flipped in rtl view " + like(viewed(flipped, .unspecified, .rightToLeft), ltr)].joined(separator: "\t"))
}
