import SwiftUI

struct BubbleSpringView: View {
    let message: ChatMessage
    @State private var appeared: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(message: ChatMessage) {
        self.message = message
        // Rows rebuilt while scrolling must not bounce again.
        _appeared = State(initialValue: message.date.timeIntervalSinceNow < -1)
    }

    private var isUser: Bool { message.role == .user }

    var body: some View {
        HStack {
            if isUser { Spacer(minLength: 48) }
            VStack(alignment: .leading, spacing: 6) {
                if isUser {
                    Text(message.text)
                } else if !message.sentences.isEmpty {
                    SentenceFadeText(sentences: message.sentences,
                                     revealed: Double(message.sentences.count))
                        .animation(.easeInOut(duration: 0.5), value: message.sentences.count)
                }
                if let error = message.error {
                    Text(error).font(.footnote).foregroundStyle(.red)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .foregroundStyle(isUser ? Color.white : Color.primary)
            .background(isUser ? Color.accentColor : Color(.secondarySystemBackground),
                        in: RoundedRectangle(cornerRadius: 20, style: .continuous))
            if !isUser { Spacer(minLength: 48) }
        }
        .scaleEffect(appeared || reduceMotion ? 1 : 0.85, anchor: isUser ? .bottomTrailing : .bottomLeading)
        .offset(y: appeared || reduceMotion ? 0 : 24)
        .opacity(appeared ? 1 : 0)
        .onAppear {
            withAnimation(.interpolatingSpring(stiffness: 260, damping: 20)) { appeared = true }
        }
    }
}

/// `revealed` animates toward the sentence count, fading each sentence in turn.
private struct SentenceFadeText: View, Animatable {
    let sentences: [String]
    var revealed: Double
    var animatableData: Double {
        get { revealed }
        set { revealed = newValue }
    }

    var body: some View {
        Text(sentences.indices.reduce(into: AttributedString()) { result, i in
            var run = AttributedString(sentences[i])
            run.foregroundColor = Color.primary.opacity(min(max(revealed - Double(i), 0), 1))
            result.append(run)
        })
    }
}
