import AppKit
import CoreGraphics

/// What the web client's idle tracking watches; the core decides from it when the user is idle.
@MainActor
final class IdleTracker {
    /// `(secondsSinceInput, lockedOrAsleep, hidden)` on every check; the core ignores repeats.
    var onCheck: ((UInt64, Bool, Bool) -> Void)?
    private var locked = false
    private var asleep = false
    private var timer: Timer?
    private var observers: [NSObjectProtocol] = []

    func start() {
        let distributed = DistributedNotificationCenter.default()
        observe(distributed, NSNotification.Name("com.apple.screenIsLocked")) { $0.locked = true }
        observe(distributed, NSNotification.Name("com.apple.screenIsUnlocked")) { $0.locked = false }
        let workspace = NSWorkspace.shared.notificationCenter
        observe(workspace, NSWorkspace.screensDidSleepNotification) { $0.asleep = true }
        observe(workspace, NSWorkspace.screensDidWakeNotification) { $0.asleep = false }
        observe(workspace, NSWorkspace.willSleepNotification) { $0.asleep = true }
        observe(workspace, NSWorkspace.didWakeNotification) { $0.asleep = false }
        observe(NotificationCenter.default, NSApplication.didChangeOcclusionStateNotification) { _ in }
        timer = Timer.scheduledTimer(withTimeInterval: 15, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.check() }
        }
        check()
    }

    private func observe(
        _ center: NotificationCenter, _ name: NSNotification.Name, _ update: @escaping (IdleTracker) -> Void
    ) {
        observers.append(center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                update(self)
                self.check()
            }
        })
    }

    private func check() {
        let anyInput = CGEventType(rawValue: ~0)!
        // Reading the time since the last input needs no accessibility permission.
        let quiet = CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: anyInput)
        // NSApp is still nil on the first check, made from the App's init.
        let hidden = NSApp?.occlusionState.contains(.visible) != true
        onCheck?(UInt64(quiet.isFinite ? max(0, quiet) : 0), locked || asleep, hidden)
    }
}
