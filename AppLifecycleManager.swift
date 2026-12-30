import Foundation
import Observation

/// IdleSleep/Wake discipline: decorative motion runs only in `.active`.
@MainActor @Observable
final class AppLifecycleManager {
    enum State { case idle, active, backgrounded }
    enum Event { case interaction, workStarted, workFinished, enteredBackground, enteredForeground }

    private(set) var state: State = .active
    var isAnimating: Bool { state == .active }

    @ObservationIgnored private var busy = 0
    @ObservationIgnored private var sleepTask: Task<Void, Never>?
    private let idleDelay: Duration = .seconds(45)

    func send(_ event: Event) {
        switch event {
        case .interaction:
            if state != .backgrounded { wake() }
        case .workStarted:
            busy += 1
            if state != .backgrounded { wake() }
        case .workFinished:
            busy = max(0, busy - 1)
            if state != .backgrounded { wake() }
        case .enteredBackground:
            sleepTask?.cancel()
            state = .backgrounded
            URLCache.shared.removeAllCachedResponses()
        case .enteredForeground:
            if state == .backgrounded { wake() }
        }
    }

    /// Enters `.active` and re-arms the single sleep timer (none while busy).
    private func wake() {
        if state != .active { state = .active }
        sleepTask?.cancel()
        guard busy == 0 else { return }
        sleepTask = Task { [weak self, idleDelay] in
            try? await Task.sleep(for: idleDelay)
            guard !Task.isCancelled else { return }
            self?.state = .idle
        }
    }
}
