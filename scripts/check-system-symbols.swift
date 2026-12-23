// Asks this Mac whether it has a symbol for each name in the table of the
// Apple-style look, ui/looks/apple/symbols.tsv (docs/design-system.md, Looks).
//
// scripts/check-looks.py holds the table to its form on every system. Whether
// a name is a symbol only an Apple system can say, and an icon whose name the
// system doesn't know shows nothing. CI runs this on its macOS runner:
//
//     swift scripts/check-system-symbols.swift ui/looks/apple/symbols.tsv
//
// A row is an icon's role, then its symbols, the newest first, each as its
// name and the SF Symbols release that added it. A name from a release newer
// than this system's isn't asked for: the row's older names are what this
// system shows.

import AppKit
import Foundation

func stop(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(2)
}

guard CommandLine.arguments.count == 2 else {
    stop("usage: swift scripts/check-system-symbols.swift ui/looks/apple/symbols.tsv")
}
let path = CommandLine.arguments[1]
guard let table = try? String(contentsOfFile: path, encoding: .utf8) else {
    stop("\(path) can't be read")
}

// A release is named by its year: macOS 11 has the symbols of 2020, macOS 15
// those of 2024 and macOS 26 those of 2025.
let major = ProcessInfo.processInfo.operatingSystemVersion.majorVersion
let systemYear = major >= 26 ? major + 1999 : major + 2009

var known: [String: Bool] = [:]
var newer = Set<String>()
var missing = 0
for (index, line) in table.components(separatedBy: "\n").enumerated() {
    if line.isEmpty || line.hasPrefix("#") {
        continue
    }
    let cells = line.components(separatedBy: "\t")
    for cell in cells.dropFirst() {
        let parts = cell.components(separatedBy: " ")
        guard parts.count == 2, let year = Int(parts[1].prefix(4)) else {
            stop("\(path):\(index + 1): `\(cell)` isn't a symbol's name and its release")
        }
        let name = parts[0]
        // A release with a point, such as 2023.3, came with a later update of
        // that year's system, which this one may not have yet.
        if year > systemYear || (year == systemYear && parts[1].contains(".")) {
            newer.insert(name)
            continue
        }
        let found = known[name] ?? (NSImage(systemSymbolName: name, accessibilityDescription: nil) != nil)
        known[name] = found
        if !found {
            print("\(path):\(index + 1): this system has no symbol named \(name), which \(cells[0]) shows")
            missing += 1
        }
    }
}

let version = ProcessInfo.processInfo.operatingSystemVersion
let system = "macOS \(version.majorVersion).\(version.minorVersion)"
let answer = missing == 0
    ? "and it has every one"
    : "and \(missing) of the table's entries name one it doesn't have"
print("Asked \(system) for \(known.count) symbols, \(answer). "
    + "Names from a newer release, not asked for: \(newer.count).")
exit(missing == 0 ? 0 : 1)
