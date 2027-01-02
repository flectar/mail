// film.swift FILM FOLDER SECONDS LEFT TOP WIDTH HEIGHT: a picture every SECONDS, the given part of it (as parts of 1),
// forty to a sheet, with the time in the corner. film.swift FILM PICTURE.png: one of its middle.
import AVFoundation
import AppKit

let a = CommandLine.arguments, asset = AVURLAsset(url: URL(fileURLWithPath: a[1])), folder = a[2]
let images = AVAssetImageGenerator(asset: asset)
images.requestedTimeToleranceBefore = .zero; images.requestedTimeToleranceAfter = .zero
images.appliesPreferredTrackTransform = true
let length = CMTimeGetSeconds(asset.duration), wide = 300.0, columns = 8, rows = 5
print("the film lasts \(length) s")
if a.count == 3 {
    let middle = try! images.copyCGImage(at: CMTime(seconds: length / 2, preferredTimescale: 600), actualTime: nil)
    try! NSBitmapImageRep(cgImage: middle).representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: folder))
    exit(0)
}
let every = Double(a[3])!, part = a[4...7].map { Double($0)! }
var pictures: [(Double, CGImage)] = [], sheet = 0, high = 0.0
func write() {
    if pictures.isEmpty { return }
    sheet += 1
    let size = CGSize(width: Double(columns) * (wide + 4), height: Double(rows) * (high + 4))
    let to = CGContext(data: nil, width: Int(size.width), height: Int(size.height), bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    NSGraphicsContext.current = NSGraphicsContext(cgContext: to, flipped: false)
    for (n, (time, picture)) in pictures.enumerated() {
        let at = CGRect(x: Double(n % columns) * (wide + 4), y: size.height - Double(n / columns + 1) * (high + 4), width: wide, height: high)
        to.draw(picture, in: at)
        (String(format: "%.2f", time) as NSString).draw(at: CGPoint(x: at.minX + 4, y: at.minY + 4), withAttributes: [.font: NSFont.boldSystemFont(ofSize: 18), .foregroundColor: NSColor.red])
    }
    let data = NSBitmapImageRep(cgImage: to.makeImage()!).representation(using: .png, properties: [:])!
    try! data.write(to: URL(fileURLWithPath: folder + String(format: "/sheet-%03d.png", sheet)))
    pictures = []
}
for time in stride(from: 0.0, to: length, by: every) {
    guard let whole = try? images.copyCGImage(at: CMTime(seconds: time, preferredTimescale: 600), actualTime: nil) else { continue }
    let w = Double(whole.width), h = Double(whole.height)
    guard let one = whole.cropping(to: CGRect(x: w * part[0], y: h * part[1], width: w * part[2], height: h * part[3])) else { continue }
    high = (wide * Double(one.height) / Double(one.width)).rounded()
    pictures.append((time, one))
    if pictures.count == columns * rows { write() }
}
write()
