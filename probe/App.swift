import SwiftUI
import UIKit
// Two prints that are ready one after the other, as from pressing Print twice, the second while the window comes up.
@main struct Small: App {
    var body: some Scene { WindowGroup { Text("Small").onAppear { DispatchQueue.main.asyncAfter(deadline: .now() + 2) { press("First"); DispatchQueue.main.asyncAfter(deadline: .now() + later) { press("Second") } } } } }
    var later: Double { Double(ProcessInfo.processInfo.environment["LATER"] ?? "") ?? 0.3 }
    func press(_ title: String) {
        var width = 0.0, height = 0.0
        flectar_paper_size(&width, &height)
        let page = CGRect(x: 0, y: 0, width: width, height: height)
        let pdf = UIGraphicsPDFRenderer(bounds: page).pdfData { c in
            c.beginPage(); NSString(string: title).draw(at: CGPoint(x: 60, y: 60), withAttributes: [.font: UIFont.systemFont(ofSize: 120)])
        }
        pdf.withUnsafeBytes { flectar_print_pdf(title, $0.baseAddress, pdf.count, width, height) }
    }
}
