#!/usr/bin/env python3
"""check-pdf-viewer.py <Build/Products/Release>

Drives the PDF preview's controls against a real PDFView in a window: page
jump and clamping, zoom range and fit, the outline, Find in PDF (count,
stepping, wrap-around, clearing) and the Dark PDF colors of marks drawn in
the view. The fixture is the eight-page document of the Linux scenario
(`pdf_viewer_tests`), written here byte by byte, so no TeX is needed.
"""
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile

repo = Path(__file__).resolve().parent.parent
products = Path(sys.argv[1]).resolve()


def fixture_pdf() -> bytes:
    """Eight 400x600 pages "Page N" + "Body text on page N."; an outline of
    Introduction (page 1), Results (page 3) and its child Table 3 (page 6)."""
    pages = 8
    page_id = lambda i: 4 + 2 * i
    outlines, intro, results, table = (4 + 2 * pages + n for n in range(4))
    objs = [
        f"<< /Type /Catalog /Pages 2 0 R /Outlines {outlines} 0 R >>",
        "<< /Type /Pages /Kids [%s] /Count %d >>" % (" ".join(f"{page_id(i)} 0 R" for i in range(pages)), pages),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    for i in range(pages):
        objs.append(f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 600] "
                    f"/Resources << /Font << /F1 3 0 R >> >> /Contents {page_id(i) + 1} 0 R >>")
        text = f"BT /F1 28 Tf 40 540 Td (Page {i + 1}) Tj ET BT /F1 14 Tf 40 380 Td (Body text on page {i + 1}.) Tj ET"
        objs.append(f"<< /Length {len(text)} >>\nstream\n{text}\nendstream")
    objs += [
        f"<< /Type /Outlines /First {intro} 0 R /Last {results} 0 R /Count 3 >>",
        f"<< /Title (Introduction) /Parent {outlines} 0 R /Next {results} 0 R /Dest [{page_id(0)} 0 R /XYZ 0 600 null] >>",
        f"<< /Title (Results) /Parent {outlines} 0 R /Prev {intro} 0 R /First {table} 0 R /Last {table} 0 R "
        f"/Count 1 /Dest [{page_id(2)} 0 R /XYZ 0 600 null] >>",
        f"<< /Title (Table 3) /Parent {results} 0 R /Dest [{page_id(5)} 0 R /XYZ 0 220 null] >>",
    ]
    pdf, offsets = b"%PDF-1.4\n", []
    for number, body in enumerate(objs, 1):
        offsets.append(len(pdf))
        pdf += f"{number} 0 obj\n{body}\nendobj\n".encode()
    xref = len(pdf)
    pdf += f"xref\n0 {len(objs) + 1}\n0000000000 65535 f \n".encode()
    pdf += b"".join(f"{offset:010} 00000 n \n".encode() for offset in offsets)
    return pdf + f"trailer\n<< /Size {len(objs) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()


check = r'''
import AppKit
import PDFKit

@main struct Check {
    @MainActor static func main() {
        // A bundled launch through LaunchServices gives the checker a
        // regular activation policy and a real event loop.
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        Task { @MainActor in
            do { try await run(); print("CHECK_COMPLETE"); fflush(nil); exit(0) }
            catch { print("FAIL", error); fflush(nil); exit(1) }
        }
        app.run()
    }

    @MainActor static func run() async throws {
        func require(_ condition: @autoclosure () -> Bool, _ message: String) {
            guard condition() else { print("FAIL", message); fflush(nil); exit(1) }
        }
        func wait(_ what: String, _ done: () -> Bool) async throws {
            for _ in 0..<500 {
                if done() { return }
                try await Task.sleep(for: .milliseconds(20))
            }
            print("FAIL timed out:", what); fflush(nil); exit(1)
        }
        let data = try Data(contentsOf: URL(fileURLWithPath: ProcessInfo.processInfo.environment["PITEX_PDF_FIXTURE"]!))
        let view = PDFView(frame: NSRect(x: 0, y: 0, width: 420, height: 500))
        view.autoScales = true
        view.displayMode = .singlePageContinuous
        let window = NSWindow(contentRect: view.frame, styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.contentView = view
        window.makeKeyAndOrderFront(nil)
        view.document = PDFDocument(data: data)
        let controls = PDFViewControls()
        controls.documentData = data
        controls.attach(view)
        try await wait("the document is attached") { controls.pageCount == 8 }
        require(controls.pageIndex == 0 && controls.autoScales,
                "a new document must start on page 1, fitted; got page \(controls.pageIndex + 1), fit \(controls.autoScales), scale \(controls.scale)")

        // Page field: 1-based, clamped to the document.
        controls.goToPage(number: 4)
        try await wait("page 4") { controls.pageIndex == 3 }
        controls.goToPage(number: 99)
        try await wait("past the end clamps to the last page") { controls.pageIndex == 7 }
        controls.goToPage(number: 0)
        try await wait("below 1 clamps to the first page") { controls.pageIndex == 0 }
        print("PASS page jump: 1-based and clamped")

        // Zoom leaves fit-width from the scale on screen; Fit restores it.
        let fitted = view.scaleFactor
        controls.zoom(by: 1.15)
        require(!controls.autoScales && abs(controls.scale - fitted * 1.15) < 0.001,
                "Zoom In must leave fit-width at 115% of the fitted scale, got \(controls.scale) from \(fitted)")
        for _ in 0..<40 { controls.zoom(by: 1 / 1.15) }
        require(abs(controls.scale - 0.2) < 0.001, "Zoom Out must stop at 20%, got \(controls.scale)")
        controls.zoom(by: 1 / 1.15)
        require(abs(controls.scale - 0.2) < 0.001, "Zoom Out at the floor must not zoom in")
        for _ in 0..<40 { controls.zoom(by: 1.15) }
        require(abs(controls.scale - 6) < 0.001, "Zoom In must stop at 600%, got \(controls.scale)")
        controls.zoomToFit()
        try await wait("Fit restores the fitted scale") { controls.autoScales && abs(view.scaleFactor - fitted) < 0.01 }
        print("PASS zoom: from the fitted scale, 20%–600%, Fit restores")

        // Fit Page: the whole 600 pt page in the pane, never wider than Fit
        // Width, kept through a resize; a zoom leaves it.
        func pageFits() -> Bool {
            let height = 600 * view.scaleFactor
            return height <= view.bounds.height && height > view.bounds.height - 40
        }
        controls.zoomToFitPage()
        require(controls.fitsPage && !controls.autoScales && pageFits() && view.scaleFactor < fitted,
                "Fit Page must show the whole page, got scale \(view.scaleFactor) in a \(view.bounds.height) pt pane")
        window.setContentSize(NSSize(width: 420, height: 380))
        try await wait("Fit Page follows a shorter pane") { controls.fitsPage && view.bounds.height < 400 && pageFits() }
        window.setContentSize(NSSize(width: 420, height: 500))
        try await wait("Fit Page follows a taller pane") { controls.fitsPage && view.bounds.height > 480 && pageFits() }
        controls.zoom(by: 1.15)
        require(!controls.fitsPage, "a zoom must leave Fit Page")
        controls.zoomToFitPage()
        controls.zoomToFit()
        try await wait("Fit Width restores the fitted scale") {
            !controls.fitsPage && controls.autoScales && abs(view.scaleFactor - fitted) < 0.01
        }
        print("PASS Fit Page: whole page, follows the pane, left by a zoom, Fit Width restores")

        // Outline: flattened depth-first; an entry jumps to its page.
        require(controls.outline.map(\.title) == ["Introduction", "Results", "Table 3"]
                && controls.outline.map(\.depth) == [0, 0, 1],
                "outline must be Introduction, Results > Table 3, got \(controls.outline.map { "\($0.depth):\($0.title)" })")
        controls.go(to: controls.outline[1])
        try await wait("Results jumps to page 3") { controls.pageIndex == 2 }
        print("PASS outline: nested entries and jump")

        // Find: case-insensitive, starts at the first hit at or after the
        // page on screen, steps with wrap-around. Hits are yellow and the
        // current one orange; it is not the view's selection.
        let yellow = NSColor.systemYellow.withAlphaComponent(0.5).usingColorSpace(.sRGB)!
        let orange = NSColor.systemOrange.withAlphaComponent(0.6).usingColorSpace(.sRGB)!
        func close(_ a: NSColor?, _ b: NSColor) -> Bool {
            guard let a = a?.usingColorSpace(.sRGB), let b = b.usingColorSpace(.sRGB) else { return false }
            return abs(a.redComponent - b.redComponent) < 0.01 && abs(a.greenComponent - b.greenComponent) < 0.01
                && abs(a.blueComponent - b.blueComponent) < 0.01 && abs(a.alphaComponent - b.alphaComponent) < 0.01
        }
        /// Pages of the hits drawn in `color`.
        func hitPages(_ color: NSColor) -> [Int] {
            (view.highlightedSelections ?? []).filter { close($0.color, color) }
                .compactMap { $0.pages.first.flatMap { view.document?.index(for: $0) } }
        }
        controls.goToPage(number: 4)
        try await wait("page 4 again") { controls.pageIndex == 3 }
        controls.find("BODY TEXT")
        try await wait("eight hits") { !controls.searching && controls.findCount == 8 }
        require(controls.findIndex == 3, "the first hit must be the one on page 4, got \(String(describing: controls.findIndex))")
        require(hitPages(orange) == [3] && hitPages(yellow) == [0, 1, 2, 4, 5, 6, 7] && view.currentSelection == nil,
                "the hit on page 4 must be orange, the others yellow, and nothing selected; orange on \(hitPages(orange))")
        for expected in [4, 5, 6, 7, 0] {
            controls.findStep(forward: true)
            require(controls.findIndex == expected && hitPages(orange) == [expected],
                    "Next must mark hit \(expected), got \(String(describing: controls.findIndex)), orange on \(hitPages(orange))")
        }
        try await wait("wrapping forward shows page 1") { controls.pageIndex == 0 }
        controls.findStep(forward: false)
        require(controls.findIndex == 7 && hitPages(orange) == [7], "Previous from the first hit must wrap to the last")

        // Dark PDF: the filter is its own inverse, so marks colored through
        // it come back as themselves; hits are recolored when it toggles.
        require(close(NSColor.white.onPaper(inverted: true), .black) && close(NSColor.black.onPaper(inverted: true), .white),
                "Dark PDF must swap black and white")
        let teal = NSColor(srgbRed: 0.3, green: 0.5, blue: 0.6, alpha: 0.4)
        require(close(teal.onPaper(inverted: true).onPaper(inverted: true), teal) && close(teal.onPaper(inverted: false), teal),
                "the Dark PDF mapping must be its own inverse")
        require(hitPages(yellow).count == 7, "hits are yellow on light paper")
        // In a dark window the filter must still see light-appearance colors:
        // the dark selection color would come out pale under white text.
        func appearance() -> NSAppearance.Name? { view.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) }
        window.appearance = NSAppearance(named: .darkAqua)
        require(appearance() == .darkAqua, "the PDF view follows its window's appearance")
        controls.inverted = true
        require(hitPages(yellow.onPaper(inverted: true)).count == 7 && hitPages(orange.onPaper(inverted: true)) == [7]
                && hitPages(yellow).isEmpty && hitPages(orange).isEmpty,
                "hits must be recolored for the Dark PDF filter")
        require(appearance() == .aqua, "Dark PDF must draw light-appearance colors under its filter")
        controls.inverted = false
        require(hitPages(yellow).count == 7 && hitPages(orange) == [7], "hits must return to yellow and orange")
        require(appearance() == .darkAqua, "without Dark PDF the view follows the window again")
        window.appearance = nil
        print("PASS find: count, start page, stepping, wrap-around and Dark PDF colors")

        controls.find("no such words")
        try await wait("no hits") { !controls.searching && controls.findCount == 0 }
        require(controls.findIndex == nil && view.highlightedSelections == nil, "a query without hits must clear the highlights")
        controls.find("text on page 3")
        try await wait("one hit") { !controls.searching && controls.findCount == 1 }
        // Closing the bar clears the query: no hit may stay marked.
        controls.find("")
        require(controls.findCount == 0 && controls.findIndex == nil && view.highlightedSelections == nil
                && view.currentSelection == nil,
                "clearing the search must drop the highlights and select nothing")
        print("PASS find: no matches and clearing")
    }
}
'''
with tempfile.TemporaryDirectory(prefix="pitex-pdf-viewer-", dir="/tmp") as directory:
    root = Path(directory)
    bundle = root / "PDFViewerCheck.app/Contents"
    (bundle / "MacOS").mkdir(parents=True)
    (bundle / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleExecutable": "check", "CFBundleIdentifier": "test.pitex.pdfviewer",
        "CFBundleDevelopmentRegion": "en", "CFBundlePackageType": "APPL",
    }))
    fixture = root / "fixture.pdf"
    fixture.write_bytes(fixture_pdf())
    source = root / "Check.swift"
    source.write_text(check)
    app_main = repo / "Mac/Sources/AppShell/PitexApp.swift"
    stripped = root / "PitexApp.swift"
    stripped.write_text(app_main.read_text().replace("@main\nstruct PitexApp", "struct PitexApp"))
    executable = bundle / "MacOS/check"
    subprocess.run(["xcrun", "swiftc", "-parse-as-library", "-swift-version", "6",
                    "-target", "arm64-apple-macos15.0", "-I", str(products),
                    str(source), str(stripped),
                    *[str(p) for p in (repo / "Mac/Sources").rglob("*.swift") if p != app_main],
                    *[str(p) for p in products.glob("*.o")], "-o", str(executable)], check=True)
    # Launch through LaunchServices like check-find-bar.py. `open -W` waits
    # but swallows the exit status — CHECK_COMPLETE is authoritative.
    out_log, err_log = root / "check.out.log", root / "check.err.log"
    app = root / "PDFViewerCheck.app"
    try:
        subprocess.run(["/usr/bin/open", "-n", "-W",
                        "--stdout", str(out_log), "--stderr", str(err_log),
                        "--env", "PI_AGENT_PATH=/usr/bin/false",
                        "--env", f"PI_CODING_AGENT_DIR={root / 'pi'}",
                        "--env", f"PITEX_PDF_FIXTURE={fixture}",
                        str(app)],
                       check=True, timeout=120)
    finally:
        subprocess.run(["/usr/bin/pkill", "-f", str(app)], check=False)
        for log in (out_log, err_log):
            if log.exists():
                print(log.read_text(errors="replace"), end="")
    output = out_log.read_text(errors="replace") if out_log.exists() else ""
    if "CHECK_COMPLETE" not in output:
        sys.exit("FAIL: completion marker missing from checker log")
