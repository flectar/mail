// roll.swift FILM FOLDER: the middle column of every picture of a film side by side, a point of the screen to a pixel,
// and the times of the pictures. A picture that looks there like the one before it is left out.
import AVFoundation
import AppKit

let a = CommandLine.arguments, asset = AVURLAsset(url: URL(fileURLWithPath: a[1])), folder = a[2]
let track = asset.tracks(withMediaType: .video)[0], reader = try! AVAssetReader(asset: asset)
let output = AVAssetReaderTrackOutput(track: track, outputSettings: [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA])
reader.add(output); reader.startReading()
var columns: [[UInt8]] = [], times = "", pictures = 0, size = ""
while let sample = output.copyNextSampleBuffer() {
    guard let picture = CMSampleBufferGetImageBuffer(sample) else { continue }
    pictures += 1
    CVPixelBufferLockBaseAddress(picture, .readOnly)
    let width = CVPixelBufferGetWidth(picture), height = CVPixelBufferGetHeight(picture), row = CVPixelBufferGetBytesPerRow(picture)
    let pixels = CVPixelBufferGetBaseAddress(picture)!.assumingMemoryBound(to: UInt8.self), scale = width > 1100 && height < 2700 ? 3 : 2
    size = "\(width) x \(height), \(scale) pixels a point"
    var column = [UInt8]()
    for y in stride(from: scale / 2, to: height, by: scale) {
        let p = pixels + y * row + width / 2 * 4
        column += [p[2], p[1], p[0]]
    }
    CVPixelBufferUnlockBaseAddress(picture, .readOnly)
    if let last = columns.last, last.count == column.count, zip(last, column).allSatisfy({ abs(Int($0) - Int($1)) < 4 }) { continue }
    if let first = columns.first, first.count != column.count { continue }
    columns.append(column)
    times += String(format: "%.4f\n", CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(sample)))
}
print("\(pictures) pictures of \(size), \(columns.count) that differ")
guard let first = columns.first else { exit(1) }
let high = first.count / 3
var all = [UInt8](repeating: 0, count: columns.count * high * 3)
for (x, column) in columns.enumerated() { for y in 0..<high { for c in 0..<3 { all[(y * columns.count + x) * 3 + c] = column[y * 3 + c] } } }
let image = CGImage(width: columns.count, height: high, bitsPerComponent: 8, bitsPerPixel: 24, bytesPerRow: columns.count * 3, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.none.rawValue), provider: CGDataProvider(data: Data(all) as CFData)!, decode: nil, shouldInterpolate: false, intent: .defaultIntent)!
try! NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: folder + "/roll.png"))
try! times.write(toFile: folder + "/roll.txt", atomically: true, encoding: .utf8)
