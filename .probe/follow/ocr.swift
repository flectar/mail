// ocr PICTURE TEXT NTH: where a text stands in a picture, "x y" in its pixels, or nothing. NTH counts from the top, or
// from the bottom below 0.
import AppKit
import Vision

let arguments = CommandLine.arguments
guard arguments.count == 4, let nth = Int(arguments[3]), nth != 0,
      let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: arguments[1]) as CFURL, nil),
      let picture = CGImageSourceCreateImageAtIndex(source, 0, nil) else { exit(2) }
let wanted = arguments[2]
let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = false
request.recognitionLanguages = ["en-US"]
do { try VNImageRequestHandler(cgImage: picture, options: [:]).perform([request]) } catch {
    FileHandle.standardError.write("\(error)\n".data(using: .utf8)!)
    exit(2)
}
var places: [CGPoint] = []
var words: [String] = []
for line in request.results ?? [] {
    guard let read = line.topCandidates(1).first else { continue }
    let text = read.string
    words.append(text)
    var from = text.startIndex
    while let hit = text.range(of: wanted, options: .caseInsensitive, range: from..<text.endIndex) {
        let box = (try? read.boundingBox(for: hit))?.boundingBox ?? line.boundingBox
        places.append(CGPoint(x: box.midX * CGFloat(picture.width), y: (1 - box.midY) * CGFloat(picture.height)))
        from = hit.upperBound
    }
}
places.sort { abs($0.y - $1.y) > 8 ? $0.y < $1.y : $0.x < $1.x }
let index = nth > 0 ? nth - 1 : places.count + nth
if places.indices.contains(index) { print(Int(places[index].x), Int(places[index].y)) }
FileHandle.standardError.write("\(wanted): \(places.count) in \(words.joined(separator: " | "))\n".data(using: .utf8)!)
