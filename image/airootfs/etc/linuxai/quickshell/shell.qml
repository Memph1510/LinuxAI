// LinuxAI's always-on layer (Quickshell), above every app:
//   - a thin status line (the core, how many questions are waiting, the clock);
//   - the AI's questions, as cards with the answers to tap (same as replying to the text);
//   - the voice indicator (listening, what it heard, speaking);
//   - the AI's pointer: an outline and a note over whatever it's talking about, in any app. Never blocks clicks.
// Everything is driven by the core's event stream (`linuxai-core follow`), so it changes as things happen.
import Quickshell
import Quickshell.Io
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

ShellRoot {
    id: root
    property var questions: []          // [{plan_id, wait: {question, opts, why, lean}}]
    property string coreState: "checking…"
    property string voiceState: ""      // "", "listening", "heard", "speaking"
    property string voiceText: ""
    property var mark: null             // {x, y, w, h, note}

    readonly property color bg: "#0b1016"
    readonly property color panel: "#111821"
    readonly property color line: "#233140"
    readonly property color fg: "#dfe7ee"
    readonly property color dim: "#8ea0b1"
    readonly property color ai: "#46c2c9"
    readonly property color you: "#e8b04a"

    // ---- the core's events -------------------------------------------------------------------------------
    Process {
        id: follow
        command: ["/usr/local/bin/linuxai-core", "follow"]
        running: true
        stdout: SplitParser {
            onRead: data => {
                let ev
                try { ev = JSON.parse(data) } catch (e) { return }
                const k = ev.kind || ""
                if (k.startsWith("plan.") && ["plan.waiting", "plan.resumed", "plan.finished", "plan.stopped", "plan.failed", "plan.needs_thought"].includes(k))
                    waiting.running = true
                else if (k === "voice.listening") { root.voiceState = "listening"; root.voiceText = ""; voiceHide.stop() }
                else if (k === "voice.heard") { root.voiceState = "heard"; root.voiceText = ev.data.text || ""; voiceHide.restart() }
                else if (k === "voice.speaking") {
                    root.voiceState = "speaking"; root.voiceText = ev.data.text || ""
                    voiceHide.interval = Math.min(30000, 1500 + root.voiceText.length * 70); voiceHide.restart()
                }
                else if (k === "voice.done") root.voiceState = ""
                else if (k === "screen.point") { root.mark = ev.data; markHide.interval = (ev.data.seconds || 8) * 1000; markHide.restart() }
            }
        }
        // If the core restarts, follow again.
        onRunningChanged: if (!running) refollow.start()
    }
    Timer { id: refollow; interval: 3000; onTriggered: follow.running = true }
    Timer { id: voiceHide; interval: 5000; onTriggered: root.voiceState = "" }
    Timer { id: markHide; interval: 8000; onTriggered: root.mark = null }

    Process {
        id: waiting
        command: ["/usr/local/bin/linuxai-core", "ctl", "{\"op\":\"waiting\"}"]
        stdout: StdioCollector {
            onStreamFinished: {
                try {
                    const plans = JSON.parse(this.text).plans || []
                    root.questions = plans.filter(p => p.wait && p.wait.question)
                    root.coreState = "core running"
                } catch (e) { root.coreState = "core not answering" }
            }
        }
    }
    Timer { interval: 30000; running: true; repeat: true; triggeredOnStart: true; onTriggered: waiting.running = true }

    Process { id: answer }
    function reply(planId, text) {
        answer.command = ["/usr/local/bin/linuxai-core", "ctl", JSON.stringify({ op: "answer", plan_id: planId, text: text, source: "human" })]
        answer.running = true
        root.questions = root.questions.filter(q => q.plan_id !== planId)
    }

    // ---- the status line ---------------------------------------------------------------------------------
    PanelWindow {
        anchors { top: true; left: true; right: true }
        implicitHeight: 28
        color: root.bg

        Text {
            anchors.left: parent.left; anchors.leftMargin: 14; anchors.verticalCenter: parent.verticalCenter
            text: "Linux<font color='#46c2c9'>AI</font>"; textFormat: Text.RichText
            color: root.fg; font.pixelSize: 14; font.bold: true
        }
        Text {
            anchors.centerIn: parent; color: root.questions.length ? root.you : root.dim; font.pixelSize: 12
            text: root.questions.length ? `${root.coreState} · ${root.questions.length} waiting for you` : root.coreState
        }
        Text {
            id: clock
            anchors.right: parent.right; anchors.rightMargin: 14; anchors.verticalCenter: parent.verticalCenter
            color: root.fg; font.pixelSize: 12
            text: Qt.formatDateTime(new Date(), "ddd h:mm ap")
            Timer { interval: 15000; running: true; repeat: true; onTriggered: clock.text = Qt.formatDateTime(new Date(), "ddd h:mm ap") }
        }
    }

    // ---- the AI's questions ------------------------------------------------------------------------------
    // Explicit sizes throughout: a layer window takes its size from these, so nothing may depend on the window.
    // These windows are never shown, hidden or resized (the first such change after start didn't reach the screen):
    // they stay mapped at a fixed size, transparent, and only what's drawn inside them changes.
    PanelWindow {
        // The screen organ never lets the AI's hands click here while a question waits (compositor.rs).
        WlrLayershell.namespace: "linuxai-questions"
        anchors { top: true; right: true }
        margins { top: 38; right: 12 }
        exclusionMode: ExclusionMode.Ignore
        implicitWidth: 380
        implicitHeight: 640
        color: "transparent"
        mask: Region { item: cards }   // clicks are caught only where a card is drawn

        Column {
            id: cards
            width: 380
            spacing: 8
            Repeater {
                model: root.questions.slice(0, 3)
                delegate: Rectangle {
                    id: qcard
                    required property var modelData
                    width: 380
                    height: inner.height + 24
                    radius: 10; color: root.panel; border.color: root.you; border.width: 1
                    Column {
                        id: inner
                        x: 12; y: 12; width: 356; spacing: 6
                        Text { width: parent.width; text: "LinuxAI needs you"; color: root.you; font.pixelSize: 11; font.bold: true }
                        Text { width: parent.width; text: qcard.modelData.wait.question; color: root.fg; font.pixelSize: 14; wrapMode: Text.Wrap }
                        Text { width: parent.width; visible: !!qcard.modelData.wait.why; text: "Why I'm unsure: " + (qcard.modelData.wait.why || ""); color: root.dim; font.pixelSize: 12; wrapMode: Text.Wrap }
                        Text { width: parent.width; visible: !!qcard.modelData.wait.lean; text: "I'd lean: " + (qcard.modelData.wait.lean || ""); color: root.dim; font.pixelSize: 12; wrapMode: Text.Wrap }
                        // A question with no ready answers: say where to answer it.
                        Text {
                            width: parent.width; wrapMode: Text.Wrap; color: root.dim; font.pixelSize: 12
                            visible: !(qcard.modelData.wait.opts && qcard.modelData.wait.opts.length)
                            text: "Answer in the LinuxAI window, or reply to the text you were sent."
                        }
                        Flow {
                            width: parent.width; spacing: 6
                            Repeater {
                                model: (qcard.modelData.wait.opts && qcard.modelData.wait.opts.length) ? qcard.modelData.wait.opts : []
                                delegate: Rectangle {
                                    required property var modelData
                                    required property int index
                                    radius: 6; height: 28; width: lbl.implicitWidth + 20
                                    color: index === 0 ? root.you : "transparent"; border.color: root.you
                                    Text { id: lbl; anchors.centerIn: parent; text: modelData; color: index === 0 ? "#2a1c02" : root.fg; font.pixelSize: 12 }
                                    MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: root.reply(qcard.modelData.plan_id, modelData) }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // ---- the voice indicator -----------------------------------------------------------------------------
    PanelWindow {
        anchors { bottom: true }
        margins { bottom: 24 }
        exclusionMode: ExclusionMode.Ignore
        implicitWidth: 600
        implicitHeight: 44
        color: "transparent"
        mask: Region {}

        Rectangle {
            visible: root.voiceState !== ""
            width: 600; height: 44; radius: 22
            color: root.panel
            border.color: root.voiceState === "speaking" ? root.ai : root.you; border.width: 2
            Rectangle {
                id: dot
                x: 18; y: 17; width: 10; height: 10; radius: 5
                color: root.voiceState === "speaking" ? root.ai : root.you
                SequentialAnimation on opacity {
                    running: root.voiceState === "listening" || root.voiceState === "speaking"; loops: Animation.Infinite
                    NumberAnimation { to: 0.25; duration: 500 } NumberAnimation { to: 1; duration: 500 }
                }
            }
            Text {
                x: 40; width: 540; height: 44; verticalAlignment: Text.AlignVCenter; elide: Text.ElideRight
                color: root.fg; font.pixelSize: 13
                text: root.voiceState === "listening" ? "Listening… press Enter when you're done"
                    : root.voiceState === "heard" ? "You: " + root.voiceText
                    : "LinuxAI: " + root.voiceText
            }
        }
    }

    // ---- the AI's pointer, over any app ------------------------------------------------------------------
    // A full-screen, fully transparent window that never takes a click; the outline and note are drawn in it.
    PanelWindow {
        id: pointerWin
        anchors { top: true; bottom: true; left: true; right: true }
        exclusionMode: ExclusionMode.Ignore
        color: "transparent"
        mask: Region {}

        // The magnifying glass: a still picture of the screen taken when the AI points, shown twice as large,
        // centred on the area, beside it (right if there's room, else left).
        Rectangle {
            id: lens
            readonly property real zoom: 2
            readonly property real cx: root.mark ? root.mark.x + root.mark.w / 2 : 0
            readonly property real cy: root.mark ? root.mark.y + root.mark.h / 2 : 0
            visible: root.mark !== null && !!root.mark.magnify
            width: 360; height: 220; radius: 12; clip: true
            color: root.panel
            x: root.mark ? (root.mark.x + root.mark.w + 24 + width < pointerWin.width ? root.mark.x + root.mark.w + 24 : Math.max(8, root.mark.x - width - 24)) : 0
            y: root.mark ? Math.min(pointerWin.height - height - 8, Math.max(8, cy - height / 2)) : 0
            ScreencopyView {
                id: grab
                captureSource: pointerWin.screen
                live: false
                width: pointerWin.width * lens.zoom
                height: pointerWin.height * lens.zoom
                x: lens.width / 2 - lens.cx * lens.zoom
                y: lens.height / 2 - lens.cy * lens.zoom
            }
            // The frame and label go on top of the picture.
            Rectangle { anchors.fill: parent; radius: 12; color: "transparent"; border.color: root.you; border.width: 3 }
            Rectangle {
                x: 10; y: 10; width: tag.implicitWidth + 14; height: 20; radius: 5; color: root.you
                Text { id: tag; anchors.centerIn: parent; text: "Magnified ×2"; color: "#2a1c02"; font.pixelSize: 11; font.bold: true }
            }
        }
        Connections {
            target: root
            function onMarkChanged() { if (root.mark && root.mark.magnify) grab.captureFrame() }
        }

        Rectangle {
            visible: root.mark !== null
            x: root.mark ? root.mark.x - 6 : 0; y: root.mark ? root.mark.y - 6 : 0
            width: root.mark ? root.mark.w + 12 : 0; height: root.mark ? root.mark.h + 12 : 0
            radius: 8; color: "transparent"; border.color: root.you; border.width: 3
        }
        Rectangle {
            visible: root.mark !== null && !!root.mark.note
            x: root.mark ? root.mark.x - 6 : 0; y: root.mark ? root.mark.y + root.mark.h + 14 : 0
            width: note.implicitWidth + 20; height: note.implicitHeight + 14; radius: 8; color: "#1c1c1e"
            Text { id: note; anchors.centerIn: parent; text: root.mark ? root.mark.note : ""; color: "white"; font.pixelSize: 13 }
        }
    }
}
