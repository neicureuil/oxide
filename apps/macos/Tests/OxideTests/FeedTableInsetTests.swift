import AppKit
import XCTest
@testable import Oxide

@MainActor
final class FeedTableInsetTests: XCTestCase {
    /// Resizing posts the frame change inside the window's layout pass; the inset waits until that pass ends,
    /// including while a live resize tracks the mouse.
    func testResizingSetsTheBottomInsetOnlyAfterTheLayoutPass() {
        let coordinator = FeedTable.Coordinator()
        defer { coordinator.stop() }
        let table = FeedTableView()
        table.addTableColumn(NSTableColumn(identifier: .init("feed")))
        let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: 300, height: 200))
        scroll.documentView = table
        scroll.automaticallyAdjustsContentInsets = false
        coordinator.table = table
        coordinator.observe(scroll)

        scroll.setFrameSize(NSSize(width: 320, height: 400))
        XCTAssertEqual(scroll.contentInsets.top, 0)

        CFRunLoopRunInMode(CFRunLoopMode(RunLoop.Mode.eventTracking.rawValue as CFString), 0.05, false)
        XCTAssertEqual(scroll.contentInsets.top, 400)

        scroll.setFrameSize(NSSize(width: 340, height: 300))
        CFRunLoopRunInMode(CFRunLoopMode.defaultMode, 0.05, false)
        XCTAssertEqual(scroll.contentInsets.top, 300)
    }
}
