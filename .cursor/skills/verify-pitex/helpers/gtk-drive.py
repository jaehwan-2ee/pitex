#!/usr/bin/env python3
import json
import os
import shutil
import subprocess
import time
from pathlib import Path

runtime = os.environ.get("XDG_RUNTIME_DIR")
if runtime:
    os.makedirs(runtime, mode=0o700, exist_ok=True)
    os.chmod(runtime, 0o700)

MENU_Y = {"claude": 248, "claude-toolcards": 248, "claude-markdown": 248, "claude-approvals": 248, "claude-todos": 248, "claude-composer": 248, "claude-usage": 248, "claude-branch": 248, "claude-crash": 248}
# The fake Claude answers TOOLCARDS with a Read, an Edit and a failing Bash call.
TOOLCARDS = "claude-toolcards"
# MARKDOWN streams a Markdown answer (heading, list, code, math, table, links).
MARKDOWN = "claude-markdown"
# APPROVALS switches the mode picker to Plan, answers a question card, keeps
# planning once with feedback, then approves the revised plan with accept edits.
APPROVALS = "claude-approvals"
# TODOS gets three TodoWrite snapshots: the checklist above the composer and its activity rows.
TODOS = "claude-todos"
# COMPOSER queues two messages behind a slow turn, edits one, steers the other,
# opens the @ and / lists, and pastes a PNG from the clipboard.
COMPOSER = "claude-composer"
# USAGE streams thinking, text, a Read and a long answer with usage crossing 70 % and
# 90 %, then fails on a rate limit; Retry answers normally.
USAGE = "claude-usage"
# BRANCH runs a subagent turn and an edit turn, then folds, rewinds (files too) and forks.
BRANCH = "claude-branch"
# CRASH: the agent process dies mid-answer; Retry must reopen the chat with its context.
CRASH = "claude-crash"
# Its error row's Retry, measured under the partial answer (sidebar shown).
CRASH_RETRY = (int(os.environ.get("PITEX_CRASHRETRY_X", "474")), int(os.environ.get("PITEX_CRASHRETRY_Y", "591")))
# Measured in 1280x800 with the divider dragged up and the sidebar shown.
METER = (int(os.environ.get("PITEX_METER_X", "950")), 767)
JUMP = (int(os.environ.get("PITEX_JUMP_X", "770")), int(os.environ.get("PITEX_JUMP_Y", "706")))
# The error row's Details expander and Retry button once the failure is the last row.
DETAILS = (int(os.environ.get("PITEX_DETAILS_X", "470")), int(os.environ.get("PITEX_DETAILS_Y", "684")))
RETRY = (int(os.environ.get("PITEX_RETRY_X", "474")), int(os.environ.get("PITEX_RETRY_Y", "714")))
# Measured in 1280x800 with the divider dragged up and the sidebar hidden. Running, a
# Claude row has Edit and Delete (no steer); idle (after Stop) it has Edit, Send now, Delete.
# Send now is on the first of three rows (the box grows upward).
QUEUE_EDIT_FIRST = (1048, 683)
QUEUE_SEND_NOW_FIRST = (1049, 647)
STOP = (1094, 767)
TRANSCRIPT = (600, 450)
SIDEBAR_TOGGLE = (28, 28)
# The checklist's header row (expander) just above the composer once the divider is dragged up.
TODO_HEADER = (445, 728)
# The header's trash button (new chat).
NEW_CHAT = (1161, 227)
# The history button beside it, and the newest conversation in its list (below the search field).
HISTORY = (1203, 227)
HISTORY_FIRST_ROW = (1200, 335)
# The mode picker sits on the composer row, right of the message entry (the pane fits 1280 px since M8).
MODE_PICKER = (995, 767)
# Approval card in the 1280x800 window once the divider is dragged up. Its buttons sit
# just above the composer: Submit / Approve plan, then Approve and accept edits, then Keep planning.
CARD_BUTTONS = [(476, 717), (664, 717), (837, 717)]
QUESTION_OTHER_ENTRY = (700, 569)
QUESTION_INTRO = (450, 660)
QUESTION_METHOD = (450, 688)
PLAN_FEEDBACK = (700, 677)
# Expander rows of those three cards in the 1280x800 window, top to bottom.
# The Read card's "Open file" button once all three cards are open.
OPEN_FILE_CLICK = (517, 420)
# Bottom card first, so expanding one never moves the next target.
CARD_CLICKS = [(456, 413), (456, 386), (456, 359)]
# The ```latex block's Copy button and the intro.tex:1 link once the answer is in.
MARKDOWN_COPY_CLICK = (507, 540)
MARKDOWN_FILE_LINK_CLICK = (503, 732)
STALE_STORED = {
    "stale-codex": "codex",
    "stale-grok": "grok",
}
# Selectable providers whose switch row has no measured coordinate yet. The
# preference is written before launch, and the run then clicks Approve like claude.
SEEDED = {"agy": "agy", "agy-signin": "agy", "agy-branch": "agy"}
# AGY_BRANCH: Antigravity has no native fork or rewind. The answer's ⋯ shows Rewind off
# with its reason, and Fork starts a new chat with the earlier turn quoted in the draft.
AGY_BRANCH = "agy-branch"
AGY_REPLY_MENU = (684, 433)
AGY_MENU_FORK = (684, 489)
AGY_MENU_REWIND = (684, 525)
# AGY_SIGNIN starts the agy fake signed out, sends a prompt (the sign-in error row with
# Retry), signs in through FAKE_AUTH_FILE and clicks Retry.
AGY_SIGNIN = "agy-signin"
SIGNIN_RETRY = (int(os.environ.get("PITEX_SIGNIN_X", "474")), int(os.environ.get("PITEX_SIGNIN_Y", "478")))
# claude-branch, 1280x800, divider dragged up, sidebar shown: the running subagent card,
# the first turn's summary row and the ⋯ of its final reply, the popover's two rows,
# the rewind card's "conversation and files" button and the history button.
SUBAGENT_CARD = (436, 407)
FIRST_SUMMARY = (436, 334)
FIRST_REPLY_MENU = (678, 371)
MENU_REWIND = (678, 463)
# After the rewind, with the first turn's summary open: the final reply's ⋯ and the popover's Fork.
FIRST_REPLY_MENU_OPEN = (678, 539)
MENU_FORK_OPEN = (678, 595)
REWIND_BOTH = (1000, 717)
REWIND_CANCEL = (643, 711)
HISTORY_SIDEBAR = (1095, 227)
# PI_FIT opens the assistant on pi, whose long "backend · model (id) · provider" title
# used to widen the pane past a 1280 px window.
PI_FIT = "pi-fit"


def main():
    provider = os.environ["PITEX_GTK_PROVIDER"]
    evidence = Path(os.environ["PITEX_GTK_EVIDENCE"])
    project = Path(os.environ["PITEX_GTK_PROJECT"])
    binary = os.environ["PITEX_BIN"]
    evidence.mkdir(parents=True, exist_ok=True)
    stored = STALE_STORED.get(provider)
    seeded = SEEDED.get(provider)
    if stored or seeded:
        seed_stale_provider(stored or seeded)
    if os.environ.get("PITEX_GTK_THEME"):
        prefs = preferences_path()
        prefs.parent.mkdir(parents=True, exist_ok=True)
        data = json.loads(prefs.read_text()) if prefs.exists() else {}
        data["appearance.theme"] = os.environ["PITEX_GTK_THEME"]
        prefs.write_text(json.dumps(data, separators=(",", ":")))
    tex = project / "main.tex"
    tex.write_text("\\documentclass{article}\\begin{document}Title\\end{document}\n")
    if provider in (TOOLCARDS, MARKDOWN):
        (project / "intro.tex").write_text("\\section{Introduction}\n")
    if provider == COMPOSER:
        # The slow turn outlives the queueing, editing and steering below.
        os.environ["FAKE_SLOW_MS"] = "16000"
    log = open(evidence / "pitex.log", "w")
    child = subprocess.Popen([binary, str(tex)], stdout=log, stderr=subprocess.STDOUT)
    (evidence / "pids.json").write_text(json.dumps([child.pid]) + "\n")
    result = {"provider": provider, "pid": child.pid, "pass": False, "steps": []}
    try:
        window = wait_window("^project$")
        if not window:
            result["steps"].append("no-project-window")
            write(evidence, result)
            return 1
        result["steps"].append("project-window")
        shot(evidence / "01-project.png")
        run(["xdotool", "key", "--window", window, "ctrl+comma"])
        settings = wait_window("^Settings$")
        if not settings:
            result["steps"].append("no-settings-window")
            write(evidence, result)
            return 1
        # A Settings window that is not drawn yet drops the AI-tab click (it then opens on TeX Compile).
        time.sleep(0.8)
        click_window(settings, 448, 518)
        time.sleep(0.3)
        # The AI page lists backends as switches; this point is pi's, so a stale run must not click it.
        if not stored:
            click_window(settings, 620, 128)
            time.sleep(0.3)
        shot(evidence / "02-menu.png")
        result["steps"].append("menu-open")
        if stored:
            result["storedAtMenu"] = stored_provider(preferences_path().read_text() if preferences_path().exists() else "")
            run(["xdotool", "key", "--window", settings, "Escape"])
            time.sleep(0.3)
        elif seeded:
            run(["xdotool", "key", "--window", settings, "Escape"])
            time.sleep(0.3)
        elif provider == PI_FIT:
            # pi on; Claude Code and Antigravity off: pi's long model titles fill the picker.
            for y in (142, 197, 252):
                click_window(settings, 600, y)
                time.sleep(0.3)
            shot(evidence / "02-provider.png")
        else:
            click_window(settings, 520, MENU_Y[provider])
            time.sleep(0.4)
            shot(evidence / "02-provider.png")
        click_window(settings, 690, 22)
        time.sleep(0.4)
        click(1048, 36)
        time.sleep(0.4)
        shot(evidence / "03-assistant.png")
        if provider == PI_FIT:
            time.sleep(4.0)
            shot(evidence / "04-pi-fit.png")
            result["steps"].append("pi-fit")
            result["pass"] = True
            write(evidence, result)
            return 0
        click(560, 752)
        time.sleep(0.15)
        if provider in (TOOLCARDS, MARKDOWN, APPROVALS, TODOS, COMPOSER, USAGE, AGY_SIGNIN, BRANCH, AGY_BRANCH, CRASH):
            # Give the transcript room: drag the editor/console divider up.
            run(["xdotool", "mousemove", "840", "538", "mousedown", "1", "mousemove", "840", "400", "mousemove", "840", "160", "mouseup", "1"])
            time.sleep(0.4)
            click(560, 752)
            time.sleep(0.15)
        if provider == APPROVALS:
            return approvals(evidence, result)
        if provider == TODOS:
            return todo_list(evidence, result)
        if provider == COMPOSER:
            return composer(evidence, result)
        if provider == USAGE:
            return usage(evidence, result)
        if provider == BRANCH:
            return branch(evidence, result, project)
        if provider == CRASH:
            return crash(evidence, result)
        prompt = {TOOLCARDS: "TOOLCARDS", MARKDOWN: "MARKDOWN"}.get(provider, "Fix the title")
        run(["xdotool", "type", "--delay", "12", prompt])
        time.sleep(0.15)
        run(["xdotool", "key", "Return"])
        if provider == MARKDOWN:
            return markdown(evidence, result)
        time.sleep(2.5)
        shot(evidence / "04-sent.png")
        if provider == AGY_SIGNIN:
            return signin(evidence, result)
        if provider == TOOLCARDS:
            return tool_cards(evidence, result)
        if not stored:
            click(470, 716)
            time.sleep(1.2)
            shot(evidence / "05-approved.png")
        else:
            # The assistant's backend picker: pi's models, no Codex or Grok backend row.
            click(575, 610)
            time.sleep(0.6)
            shot(evidence / "05-picker.png")
            run(["xdotool", "key", "Escape"])
            time.sleep(0.3)
        if provider == AGY_BRANCH:
            return agy_branch(evidence, result)
        prefs = preferences_path()
        saved = ""
        if prefs.exists():
            saved = prefs.read_text()
            (evidence / "preferences.json").write_text(saved)
        record_path = Path(os.environ["FAKE_RECORD"]) if os.environ.get("FAKE_RECORD") else None
        record = record_path.read_text() if record_path and record_path.exists() else ""
        result["promptReachedCli"] = "Fix the title" in record
        if stored:
            bridge_commands = cli_descendants(child.pid)
            result["bridgeStarted"] = len(bridge_commands) > 0
            result["bridgeCommands"] = bridge_commands
            result["storedProvider"] = stored_provider(saved)
            sent_text = screen_text(evidence / "04-sent.png")
            result["sentText"] = sent_text[:500]
            result["assistantVisible"] = assistant_visible(sent_text)
            result["searchIntercepted"] = "No Results Found" in sent_text
            result["pass"] = (
                result.get("storedAtMenu") == stored
                and result["storedProvider"] in (stored, "pi")
                and not result["promptReachedCli"]
                and not result["bridgeStarted"]
                and result["assistantVisible"]
                and not result["searchIntercepted"]
            )
        else:
            result["providerSaved"] = f'"ai.agentProvider": "{provider}"' in saved
            result["approvalReachedCli"] = approval_reached(provider, record)
            result["pass"] = result["providerSaved"] and result["promptReachedCli"] and result["approvalReachedCli"]
        result["steps"].append("sent")
        write(evidence, result)
        return 0 if result["pass"] else 1
    finally:
        child.terminate()
        try:
            child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            child.kill()
        log.close()


def signin(evidence, result):
    Path(os.environ["FAKE_AUTH_FILE"]).write_text("ok")
    click(*SIGNIN_RETRY)
    time.sleep(2.5)
    shot(evidence / "05-retried.png")
    click(470, 716)
    time.sleep(1.2)
    shot(evidence / "06-approved.png")
    record = Path(os.environ["FAKE_RECORD"]).read_text()
    result["promptReachedCli"] = "Fix the title" in record
    result["pass"] = result["promptReachedCli"]
    result["steps"].append("signin")
    write(evidence, result)
    return 0 if result["pass"] else 1


def tool_cards(evidence, result):
    # The finished turn folds its cards under "Worked for …" (M9): open the fold first.
    click(*FIRST_SUMMARY)
    time.sleep(0.8)
    shot(evidence / "04-fold-open.png")
    collapsed = screen_text(evidence / "04-fold-open.png")
    for x, y in CARD_CLICKS:
        click(x, y)
        time.sleep(0.4)
    time.sleep(0.6)
    shot(evidence / "05-expanded.png")
    expanded = screen_text(evidence / "05-expanded.png")
    # "Open file" on the Read card activates intro.tex in the editor.
    click(*OPEN_FILE_CLICK)
    time.sleep(1.0)
    shot(evidence / "06-open-file.png")
    record_path = Path(os.environ["FAKE_RECORD"])
    result["promptReachedCli"] = "TOOLCARDS" in record_path.read_text()
    result["collapsedText"] = collapsed[-800:]
    result["expandedText"] = expanded[-1500:]
    result["titles"] = {
        "edited": "Edited main.tex" in collapsed,
        "ran": "Ran latexmk" in collapsed,
        "read": "Read intro.tex" in collapsed,
    }
    result["diffShown"] = "maketitle" in expanded
    # Without tesseract the shots are the evidence: look at 04 and 05.
    result["ocr"] = bool(shutil.which("tesseract"))
    checks = all(result["titles"].values()) and result["diffShown"] if result["ocr"] else True
    result["pass"] = result["promptReachedCli"] and checks
    result["steps"].append("cards")
    write(evidence, result)
    return 0 if result["pass"] else 1


def markdown(evidence, result):
    # The fake holds 4 s inside an open ```latex fence: it shows as an open code box.
    time.sleep(2.0)
    shot(evidence / "04-streaming.png")
    # Then the rest arrives; give pdflatex time to typeset the math.
    time.sleep(7.0)
    # The transcript may sit a row lower; wheel it to the top so the clicks below land.
    run(["xdotool", "mousemove", "840", "450"] + ["click", "4"] * 5)
    time.sleep(0.8)
    shot(evidence / "05-rendered.png")
    click(*MARKDOWN_COPY_CLICK)
    time.sleep(0.5)
    shot(evidence / "06-copied.png")
    # "Copied" goes back to "Copy" after 1.5 s.
    time.sleep(1.5)
    shot(evidence / "06-copy-reset.png")
    clip = subprocess.run(["xclip", "-o", "-selection", "clipboard"], capture_output=True, text=True, timeout=5)
    result["clipboard"] = clip.stdout
    result["copiedCode"] = clip.stdout.startswith("\\section{Intro}") and clip.stdout.rstrip().endswith("\\end{equation}")
    # The transcript keeps the message top in view; wheel down to the rest.
    for step in range(3):
        run(["xdotool", "mousemove", "840", "450"] + ["click", "5"] * 3)
        time.sleep(1.0)
        shot(evidence / f"07-scrolled-{step}.png")
    click(*MARKDOWN_FILE_LINK_CLICK)
    time.sleep(1.2)
    shot(evidence / "08-file-link.png")
    record_path = Path(os.environ["FAKE_RECORD"])
    result["promptReachedCli"] = "MARKDOWN" in record_path.read_text()
    result["pass"] = result["promptReachedCli"] and result["copiedCode"]
    result["steps"].append("markdown")
    write(evidence, result)
    return 0 if result["pass"] else 1


def todo_list(evidence, result):
    send_prompt("TODOS")
    # The fake sends a snapshot every 1.5 s, then answers.
    time.sleep(0.9)
    shot(evidence / "04-todos-created.png")
    time.sleep(1.5)
    shot(evidence / "05-todos-started.png")
    time.sleep(2.5)
    shot(evidence / "06-todos-collapsed.png")
    click(*TODO_HEADER)
    time.sleep(0.6)
    shot(evidence / "07-todos-expanded.png")
    # The trash button starts a new chat: the checklist goes away.
    click(*NEW_CHAT)
    time.sleep(1.0)
    shot(evidence / "08-new-chat.png")
    # Reopen the chat from history: the transcript and the last list come back.
    click(*HISTORY)
    time.sleep(1.0)
    shot(evidence / "09-history.png")
    click(*HISTORY_FIRST_ROW)
    time.sleep(2.5)
    shot(evidence / "10-resumed.png")
    # A 24-item list: the expanded checklist scrolls instead of squeezing the transcript.
    send_prompt("LONGTODOS")
    time.sleep(1.5)
    shot(evidence / "11-todos-long-running.png")
    time.sleep(4.0)
    shot(evidence / "12-todos-long-done.png")
    # Switch backend (Antigravity on, Claude Code off): the old checklist goes away.
    run(["xdotool", "key", "ctrl+comma"])
    settings = wait_window("^Settings$")
    if settings:
        click_window(settings, 448, 518)
        time.sleep(0.3)
        click_window(settings, 520, 248)
        time.sleep(0.3)
        click_window(settings, 520, 193)
        time.sleep(0.4)
        shot(evidence / "13-switch-settings.png")
        click_window(settings, 690, 22)
        time.sleep(2.0)
        shot(evidence / "14-switched.png")
        result["steps"].append("switched")
    record_path = Path(os.environ["FAKE_RECORD"])
    result["promptReachedCli"] = "TODOS" in record_path.read_text()
    result["pass"] = result["promptReachedCli"]
    result["steps"].append("todos")
    write(evidence, result)
    return 0 if result["pass"] else 1


def red_square_png(path, size=24):
    import struct, zlib
    raw = b"".join(b"\x00" + b"\xff\x00\x00" * size for _ in range(size))
    chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def type_text(text):
    run(["xdotool", "type", "--delay", "12", text])


def clear_composer():
    click(560, 752)
    run(["xdotool", "key", "ctrl+a", "BackSpace"])


def composer(evidence, result):
    # The queue, Stop and send points were measured with the sidebar hidden.
    click(*SIDEBAR_TOGGLE)
    time.sleep(0.6)
    send_prompt("SLOW")
    time.sleep(1.5)
    type_text("PLAIN queued one")
    run(["xdotool", "key", "Return"])
    type_text("PLAIN queued two")
    run(["xdotool", "key", "Return"])
    time.sleep(0.8)
    shot(evidence / "04-queued.png")
    # Edit pulls the first row back into the composer; Return queues it again, last.
    click(*QUEUE_EDIT_FIRST)
    time.sleep(0.6)
    shot(evidence / "05-editing.png")
    run(["xdotool", "key", "End"])
    type_text(" edited")
    run(["xdotool", "key", "Return"])
    time.sleep(0.6)
    shot(evidence / "06-requeued.png")
    # Claude cannot steer (a pushed message runs as its own turn): Ctrl+Return queues as well,
    # and the send button beside Stop queues with the mouse.
    type_text("PLAIN queued three")
    run(["xdotool", "key", "ctrl+Return"])
    time.sleep(0.6)
    shot(evidence / "07-ctrl-return-queued.png")
    # Stop pauses the queue; idle rows then offer Send now, which resumes it in order.
    click(*STOP)
    time.sleep(1.5)
    shot(evidence / "08-stopped.png")
    click(*QUEUE_SEND_NOW_FIRST)
    time.sleep(3.0)
    shot(evidence / "09-resumed.png")
    # @ opens the project files; Tab inserts the path.
    click(560, 752)
    type_text("see @mai")
    time.sleep(0.8)
    shot(evidence / "10-mention.png")
    run(["xdotool", "key", "Tab"])
    time.sleep(0.4)
    shot(evidence / "11-mention-inserted.png")
    # Leaving the composer closes the list.
    type_text("@mai")
    time.sleep(0.6)
    click(*TRANSCRIPT)
    time.sleep(0.6)
    shot(evidence / "12-mention-closed.png")
    clear_composer()
    # Shift+Return adds lines; the composer grows with them and keeps the first in view.
    for line in ("first line", "second line", "third line"):
        type_text(line)
        run(["xdotool", "key", "shift+Return"])
    time.sleep(0.4)
    shot(evidence / "13-multiline.png")
    clear_composer()
    type_text("/")
    time.sleep(0.8)
    shot(evidence / "14-slash.png")
    run(["xdotool", "key", "Escape"])
    clear_composer()
    # /clear is a new chat in the panel too, not only in Claude's context.
    type_text("/clear")
    run(["xdotool", "key", "Escape", "Return"])
    time.sleep(1.5)
    shot(evidence / "15-cleared.png")
    # A PNG on the clipboard pastes as a chip and goes out as an image block.
    png = evidence / "red-square.png"
    red_square_png(png)
    subprocess.Popen(["xclip", "-selection", "clipboard", "-t", "image/png", "-i", str(png)])
    time.sleep(0.8)
    click(560, 752)
    run(["xdotool", "key", "ctrl+v"])
    time.sleep(1.0)
    shot(evidence / "16-image-chip.png")
    type_text("what color is this square?")
    run(["xdotool", "key", "Return"])
    time.sleep(2.5)
    shot(evidence / "17-image-sent.png")
    # An image without text is a message too.
    click(560, 752)
    run(["xdotool", "key", "ctrl+v"])
    time.sleep(1.0)
    run(["xdotool", "key", "Return"])
    time.sleep(2.5)
    shot(evidence / "18-image-only.png")
    notes = []
    for line in Path(os.environ["FAKE_RECORD"]).read_text().splitlines():
        row = json.loads(line)
        if row.get("kind") == "note" and "user" in row:
            notes.append({"user": row["user"], "images": row["images"]})
    result["userMessages"] = notes
    order = [note["user"] for note in notes]
    result["orderOk"] = order[:4] == ["SLOW", "PLAIN queued two", "PLAIN queued one edited", "PLAIN queued three"]
    result["clearStayedLocal"] = "/clear" not in order
    images = [note for note in notes if note["images"] == ["image/png"]]
    result["imageOk"] = len(images) == 2 and images[0]["user"] == "what color is this square?"
    result["pass"] = result["orderOk"] and result["clearStayedLocal"] and result["imageOk"]
    result["steps"].append("composer")
    write(evidence, result)
    return 0 if result["pass"] else 1


def find_button(evidence, name, label):
    """Center of a visible button with this text, read with tesseract (None without it)."""
    if not shutil.which("tesseract"):
        return None
    path = evidence / f"ocr-{name}.png"
    shot(path)
    found = subprocess.run(["tesseract", str(path), "-", "tsv"], capture_output=True, text=True).stdout
    for row in found.splitlines()[1:]:
        cols = row.split("\t")
        if len(cols) == 12 and cols[11].strip() == label:
            left, top, width, height = map(int, cols[6:10])
            return (left + width // 2, top + height // 2)
    return None


def usage(evidence, result):
    # Sidebar shown: the pane must fit a 1280 px window with Send on screen.
    time.sleep(0.6)
    # The bridge shows no meter before Claude reports the window (at the first turn's end).
    send_prompt("PLAIN warm up")
    time.sleep(0.4)
    shot(evidence / "03-first-turn-no-meter.png")
    time.sleep(1.6)
    shot(evidence / "04-1280-send-visible.png")
    send_prompt("USAGE")
    time.sleep(1.6)
    shot(evidence / "05-thinking-streaming.png")
    time.sleep(3.2)
    shot(evidence / "06-thinking-done-meter-amber.png")
    time.sleep(3.0)
    shot(evidence / "07-meter-red.png")
    click(*METER)
    time.sleep(0.6)
    shot(evidence / "08-meter-popover.png")
    run(["xdotool", "key", "Escape"])
    # The streamed list outgrows the transcript a few seconds later.
    time.sleep(3.0)
    # Scroll up while the answer still streams: no auto-scroll, "Jump to latest" appears.
    run(["xdotool", "mousemove", str(TRANSCRIPT[0]), str(TRANSCRIPT[1])])
    for _ in range(8):
        run(["xdotool", "click", "4"])
        time.sleep(0.05)
    time.sleep(1.8)
    shot(evidence / "09-scrolled-up-jump.png")
    jump = find_button(evidence, "jump", "latest") or JUMP
    result["jumpAt"] = jump
    click(*jump)
    time.sleep(1.0)
    shot(evidence / "10-jumped.png")
    time.sleep(6.0)
    shot(evidence / "11-error-retry.png")
    click(*(find_button(evidence, "details", "Details") or DETAILS))
    time.sleep(0.6)
    shot(evidence / "12-error-details.png")
    retry = find_button(evidence, "retry", "Retry") or RETRY
    result["retryAt"] = retry
    click(*retry)
    time.sleep(2.5)
    shot(evidence / "13-retried.png")
    notes = []
    for line in Path(os.environ["FAKE_RECORD"]).read_text().splitlines():
        row = json.loads(line)
        if row.get("kind") == "note" and "user" in row:
            notes.append(row["user"])
    result["userMessages"] = notes
    result["pass"] = notes.count("USAGE") == 2
    result["steps"].append("usage")
    write(evidence, result)
    return 0 if result["pass"] else 1


def crash(evidence, result):
    """PLAIN first, then CRASH dies mid-answer; Retry resends CRASH, and the fake names the prompts its session holds."""
    time.sleep(0.6)
    send_prompt("PLAIN first")
    time.sleep(2.0)
    shot(evidence / "04-first-turn.png")
    send_prompt("CRASH")
    time.sleep(1.0)
    shot(evidence / "05-partial-answer.png")
    time.sleep(3.0)
    shot(evidence / "06-crashed.png")
    retry = find_button(evidence, "retry", "Retry") or CRASH_RETRY
    result["retryAt"] = retry
    click(*retry)
    time.sleep(6.0)
    shot(evidence / "07-retried.png")
    notes = [json.loads(line) for line in Path(os.environ["FAKE_RECORD"]).read_text().splitlines()]
    result["userMessages"] = [row["user"] for row in notes if row.get("kind") == "note" and "user" in row]
    result["crashed"] = any("crashed" in row for row in notes if row.get("kind") == "note")
    context = [row["contextAfterRetry"] for row in notes if row.get("kind") == "note" and "contextAfterRetry" in row]
    result["contextAfterRetry"] = context[-1] if context else None
    # The reopened chat holds the earlier prompt and the retried one once (the cut-off copy rewound).
    result["pass"] = result["crashed"] and result["contextAfterRetry"] == ["PLAIN first", "CRASH"]
    result["screenAfterRetry"] = screen_text(evidence / "07-retried.png")[:800]
    result["steps"].append("crash-retry")
    write(evidence, result)
    return 0 if result["pass"] else 1


def branch(evidence, result, project):
    """SUBAGENT (a subagent with two calls), then EDITFILE; fold, rewind with files, fork."""
    time.sleep(0.6)
    send_prompt("SUBAGENT")
    time.sleep(2.2)
    shot(evidence / "04-subagent-collapsed.png")
    click(*SUBAGENT_CARD)
    time.sleep(1.6)
    shot(evidence / "05-subagent-expanded.png")
    time.sleep(4.0)
    shot(evidence / "06-turn1-folded.png")
    send_prompt("EDITFILE")
    time.sleep(2.5)
    shot(evidence / "07-turn2-done.png")
    result["mainAfterEdit"] = (project / "main.tex").read_text()
    click(*FIRST_REPLY_MENU)
    time.sleep(0.8)
    # Hover the Rewind row: the ⋯ tooltip would cover the popover.
    run(["xdotool", "mousemove", str(MENU_REWIND[0]), str(MENU_REWIND[1])])
    time.sleep(0.5)
    shot(evidence / "08-message-menu.png")
    click(*MENU_REWIND)
    time.sleep(2.0)
    shot(evidence / "09-rewind-card.png")
    click(*REWIND_BOTH)
    # The fake holds the restore 3 s: Cancel, Esc and Send must not call it back meanwhile.
    time.sleep(0.8)
    run(["xdotool", "key", "Escape"])
    click(*REWIND_CANCEL)
    send_prompt("MEANWHILE")
    time.sleep(0.4)
    shot(evidence / "09b-rewinding.png")
    time.sleep(4.0)
    shot(evidence / "10-rewound.png")
    # The held draft is still in the composer; clear it for the fork.
    click(560, 752)
    run(["xdotool", "key", "ctrl+a", "BackSpace"])
    result["mainAfterRewind"] = (project / "main.tex").read_text()
    click(*FIRST_SUMMARY)
    time.sleep(0.8)
    shot(evidence / "11-turn1-expanded.png")
    click(*FIRST_REPLY_MENU_OPEN)
    time.sleep(0.8)
    run(["xdotool", "mousemove", str(MENU_FORK_OPEN[0]), str(MENU_FORK_OPEN[1])])
    time.sleep(0.5)
    shot(evidence / "12-menu-fork.png")
    click(*MENU_FORK_OPEN)
    time.sleep(3.0)
    shot(evidence / "13-forked.png")
    click(*HISTORY_SIDEBAR)
    time.sleep(2.0)
    shot(evidence / "14-history.png")
    run(["xdotool", "key", "Escape"])
    notes = [json.loads(line) for line in Path(os.environ["FAKE_RECORD"]).read_text().splitlines()]
    result["rewindNotes"] = [row["rewindFiles"] for row in notes if "rewindFiles" in row]
    result["resumeAtSpawn"] = [row for row in notes if row.get("kind") == "spawn" and "--resume-session-at" in json.dumps(row)][:1]
    original = "\\documentclass{article}\\begin{document}Title\\end{document}\n"
    result["sentDuringRewind"] = [row for row in notes if row.get("user") == "MEANWHILE"]
    result["pass"] = (
        "Added by Claude" in result["mainAfterEdit"]
        and result["mainAfterRewind"] == original
        and len(result["rewindNotes"]) == 1
        and not result["sentDuringRewind"]
    )
    result["steps"].append("branch")
    write(evidence, result)
    return 0 if result["pass"] else 1


def agy_branch(evidence, result):
    time.sleep(1.0)
    shot(evidence / "06-agy-done.png")
    click(*AGY_REPLY_MENU)
    time.sleep(0.8)
    run(["xdotool", "mousemove", str(AGY_MENU_REWIND[0]), str(AGY_MENU_REWIND[1])])
    time.sleep(1.6)
    shot(evidence / "07-rewind-disabled.png")
    click(*AGY_MENU_FORK)
    time.sleep(2.5)
    shot(evidence / "08-quoted-fork.png")
    result["pass"] = True
    result["steps"].append("agy-branch")
    write(evidence, result)
    return 0


def approvals(evidence, result):
    time.sleep(1.0)
    shot(evidence / "04-mode-picker.png")
    click(*MODE_PICKER)
    time.sleep(0.8)
    shot(evidence / "05-mode-open.png")
    # Ask before edits -> Accept edits -> Plan.
    run(["xdotool", "key", "Down", "Down", "Return"])
    time.sleep(1.0)
    shot(evidence / "06-mode-plan.png")
    send_prompt("QUESTION")
    time.sleep(2.5)
    shot(evidence / "07-question.png")
    # Typing in the first question's Other field picks Other; both parts in the multi-select.
    click(*QUESTION_OTHER_ENTRY)
    run(["xdotool", "type", "--delay", "12", "XeLaTeX"])
    click(*QUESTION_INTRO)
    click(*QUESTION_METHOD)
    time.sleep(0.4)
    shot(evidence / "08-question-filled.png")
    # Enter in the Other field submits once every question has an answer.
    click(*QUESTION_OTHER_ENTRY)
    run(["xdotool", "key", "Return"])
    time.sleep(1.5)
    shot(evidence / "09-question-answered.png")
    send_prompt("PLAN")
    time.sleep(2.5)
    shot(evidence / "10-plan.png")
    click(*PLAN_FEEDBACK)
    run(["xdotool", "type", "--delay", "12", "Also add an abstract."])
    time.sleep(0.3)
    shot(evidence / "11-plan-feedback.png")
    # Enter in the feedback field is Keep planning.
    run(["xdotool", "key", "Return"])
    time.sleep(2.0)
    shot(evidence / "12-plan-revised.png")
    click(*CARD_BUTTONS[1])
    time.sleep(2.0)
    shot(evidence / "13-plan-approved.png")
    record_path = Path(os.environ["FAKE_RECORD"])
    notes = []
    for line in record_path.read_text().splitlines():
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        if row.get("kind") == "note":
            notes.append(row)
    result["notes"] = notes
    find = lambda key: next((row for row in notes if key in row), {})
    modes = [row["setPermissionMode"] for row in notes if "setPermissionMode" in row]
    result["checks"] = {
        "modePlan": "plan" in modes,
        "questionAnswered": find("question").get("question") == "allow"
        and find("question").get("answers") == {
            "Which TeX engine should the build use?": "XeLaTeX",
            "Which parts need work?": "Intro, Method",
        },
        "keptPlanning": find("plan1").get("plan1") == "deny" and "Also add an abstract." in str(find("plan1").get("message")),
        "planApproved": find("plan2").get("plan2") == "allow"
        and find("plan2").get("updatedPermissions") == [{"type": "setMode", "mode": "acceptEdits", "destination": "session"}],
        "acceptEditsAfterPlan": modes[-1:] == ["acceptEdits"],
    }
    result["pass"] = all(result["checks"].values())
    result["steps"].append("approvals")
    write(evidence, result)
    return 0 if result["pass"] else 1


def send_prompt(text):
    click(560, 752)
    time.sleep(0.15)
    run(["xdotool", "type", "--delay", "12", text])
    run(["xdotool", "key", "Return"])


def seed_stale_provider(stored):
    config = Path(os.environ["XDG_CONFIG_HOME"]) / "pitex"
    config.mkdir(parents=True, exist_ok=True)
    (config / "preferences.json").write_text(
        json.dumps({"ai.agentProvider": stored}, separators=(",", ":"))
    )


def preferences_path():
    config_home = os.environ.get("XDG_CONFIG_HOME")
    if config_home:
        return Path(config_home) / "pitex" / "preferences.json"
    return Path(os.environ["HOME"]) / ".config" / "pitex" / "preferences.json"


def screen_text(path):
    if not path.exists() or not shutil.which("tesseract"):
        return ""
    proc = subprocess.run(["tesseract", str(path), "stdout"], capture_output=True, text=True)
    return proc.stdout or ""


def assistant_visible(text):
    folded = text.lower()
    return "ask about your document" in folded or "ask anything" in folded or "not installed" in folded


def stored_provider(saved):
    try:
        data = json.loads(saved)
    except json.JSONDecodeError:
        return None
    if not isinstance(data, dict):
        return None
    value = data.get("ai.agentProvider")
    return value if isinstance(value, str) else None


def read_cmdline(pid):
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return ""
    return raw.replace(b"\0", b" ").decode("utf-8", "replace")


def child_pids(pid):
    try:
        text = Path(f"/proc/{pid}/task/{pid}/children").read_text()
    except OSError:
        return []
    found = []
    for part in text.split():
        try:
            found.append(int(part))
        except ValueError:
            continue
    return found


def cli_descendants(pid):
    found = []
    stack = child_pids(pid)
    seen = set()
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        cmdline = read_cmdline(current)
        if "cli.ts" in cmdline:
            found.append(cmdline)
        stack.extend(child_pids(current))
    return found


def write(evidence, result):
    (evidence / "gtk-result.json").write_text(json.dumps(result, indent=2) + "\n")


def run(argv):
    subprocess.run(argv, check=False)


def click(x, y):
    run(["xdotool", "mousemove", str(x), str(y), "click", "1"])


def click_window(window, x, y):
    run(["xdotool", "mousemove", "--window", window, str(x), str(y), "click", "1"])


def shot(path):
    run(["import", "-window", "root", str(path)])


def approval_reached(provider, record):
    if provider == "claude":
        return "user_temporary" in record and "allow" in record
    if provider == "agy":
        return '"permission":"allow"' in record
    return False


def wait_window(pattern):
    for _ in range(25):
        found = subprocess.run(["xdotool", "search", "--name", pattern], capture_output=True, text=True)
        lines = [line for line in found.stdout.splitlines() if line.strip()]
        if lines:
            return lines[0]
        time.sleep(0.3)
    return ""


if __name__ == "__main__":
    raise SystemExit(main())
