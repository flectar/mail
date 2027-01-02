// ocr PICTURE TEXT NTH: where a text stands in a picture, "x y" in its pixels, or nothing. NTH counts from the top, or
// from the bottom below 0. ocr --test draws a word and says which way of reading works on this machine; OCR_WAY keeps it.
import AppKit
import CoreML
import Vision

func complain(_ text: String) { FileHandle.standardError.write("\(text)\n".data(using: .utf8)!) }

struct Word { let text: String; let whole: CGRect; let box: (Range<String.Index>) -> CGRect }

// Vision's boxes start at the bottom left and go from 0 to 1.
func vision(_ picture: CGImage, _ level: VNRequestTextRecognitionLevel, cpu: Bool) throws -> [Word] {
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = level
    request.usesLanguageCorrection = false
    request.recognitionLanguages = ["en-US"]
    if cpu, #available(macOS 14.0, *) {
        for (stage, choices) in try request.supportedComputeStageDevices {
            for choice in choices { if case .cpu = choice { request.setComputeDevice(choice, for: stage) } }
        }
    }
    try VNImageRequestHandler(cgImage: picture, options: [:]).perform([request])
    return (request.results ?? []).compactMap { line in
        guard let read = line.topCandidates(1).first else { return nil }
        return Word(text: read.string, whole: line.boundingBox) { (try? read.boundingBox(for: $0))?.boundingBox ?? line.boundingBox }
    }
}

// Tesseract, if the machine has it: its words of one line, joined.
func tesseract(_ picture: CGImage) throws -> [Word] {
    let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: folder) }
    let file = folder.appendingPathComponent("a.png")
    guard let to = CGImageDestinationCreateWithURL(file as CFURL, "public.png" as CFString, 1, nil) else { throw NSError(domain: "png", code: 1) }
    CGImageDestinationAddImage(to, picture, nil); CGImageDestinationFinalize(to)
    let task = Process(); let out = Pipe()
    task.executableURL = URL(fileURLWithPath: "/opt/homebrew/bin/tesseract")
    task.arguments = [file.path, "-", "--psm", "11", "tsv"]; task.standardOutput = out; task.standardError = FileHandle.nullDevice
    try task.run()
    let read = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self); task.waitUntilExit()
    if task.terminationStatus != 0 { throw NSError(domain: "tesseract", code: Int(task.terminationStatus)) }
    let wide = Double(picture.width), high = Double(picture.height)
    var lines: [String: [(String, CGRect)]] = [:]; var order: [String] = []
    for row in read.split(separator: "\n").dropFirst() {
        let c = row.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
        guard c.count == 12, c[0] == "5", !c[11].trimmingCharacters(in: .whitespaces).isEmpty,
              let x = Double(c[6]), let y = Double(c[7]), let w = Double(c[8]), let h = Double(c[9]) else { continue }
        let key = c[1...4].joined(separator: "-")
        if lines[key] == nil { order.append(key) }
        // Each with its type: older compilers can't choose between the kinds of numbers here.
        let left: Double = x / wide, bottom: Double = 1.0 - (y + h) / high, width: Double = w / wide, height: Double = h / high
        lines[key, default: []].append((c[11], CGRect(x: left, y: bottom, width: width, height: height)))
    }
    return order.map { key in
        let words = lines[key]!
        let text = words.map(\.0).joined(separator: " ")
        let whole = words.map(\.1).reduce(words[0].1) { $0.union($1) }
        return Word(text: text, whole: whole) { hit in
            var from = text.startIndex; var found: CGRect?
            for (word, box) in words {
                let to = text.index(from, offsetBy: word.count)
                if from < hit.upperBound && hit.lowerBound < to { found = found?.union(box) ?? box }
                from = to < text.endIndex ? text.index(after: to) : to
            }
            return found ?? whole
        }
    }
}

let ways: [(String, (CGImage) throws -> [Word])] = [
    ("accurate", { try vision($0, .accurate, cpu: false) }),
    ("accurate on the processor", { try vision($0, .accurate, cpu: true) }),
    ("fast", { try vision($0, .fast, cpu: false) }),
    ("fast on the processor", { try vision($0, .fast, cpu: true) }),
    ("tesseract", tesseract),
]
let kept = ProcessInfo.processInfo.environment["OCR_WAY"] ?? ""

if CommandLine.arguments.dropFirst().first == "--test" {
    let size = 900, high = 300
    let context = CGContext(data: nil, width: size, height: high, bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    context.setFillColor(CGColor(gray: 1, alpha: 1)); context.fill(CGRect(x: 0, y: 0, width: size, height: high))
    NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
    NSAttributedString(string: "Add a description", attributes: [.font: NSFont.systemFont(ofSize: 48), .foregroundColor: NSColor.black]).draw(at: CGPoint(x: 40, y: 120))
    let picture = context.makeImage()!
    var best: Int?
    for (index, way) in ways.enumerated() {
        do {
            let read = try way.1(picture).map(\.text).joined(separator: " | ")
            print("\(way.0): \"\(read)\"")
            if best == nil, read.contains("Add a description") { best = index }
        } catch { print("\(way.0): \(error)") }
    }
    if let best { try! "\(best)".write(toFile: kept, atomically: true, encoding: .utf8); print("taken: \(ways[best].0)") } else { print("NO way to read works"); exit(1) }
    exit(0)
}

let arguments = CommandLine.arguments
guard arguments.count == 4, let nth = Int(arguments[3]), nth != 0,
      let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: arguments[1]) as CFURL, nil),
      let picture = CGImageSourceCreateImageAtIndex(source, 0, nil) else { exit(2) }
let wanted = arguments[2]
let way = Int((try? String(contentsOfFile: kept, encoding: .utf8)) ?? "0") ?? 0
let read: [Word]
do { read = try ways[way].1(picture) } catch { complain("\(ways[way].0): \(error)"); exit(2) }
var places: [CGPoint] = []
for line in read {
    var from = line.text.startIndex
    while let hit = line.text.range(of: wanted, options: .caseInsensitive, range: from..<line.text.endIndex) {
        let box = line.box(hit)
        places.append(CGPoint(x: box.midX * CGFloat(picture.width), y: (1 - box.midY) * CGFloat(picture.height)))
        from = hit.upperBound
    }
}
places.sort { abs($0.y - $1.y) > 8 ? $0.y < $1.y : $0.x < $1.x }
let index = nth > 0 ? nth - 1 : places.count + nth
if places.indices.contains(index) { print(Int(places[index].x), Int(places[index].y)) }
complain("\(wanted): \(places.count) in \(read.map(\.text).joined(separator: " | "))")
