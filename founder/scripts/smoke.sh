#!/usr/bin/env bash
# usage: smoke.sh --app PATH/TO/Founder.app [--work DIR] [--keep]
#   Drives Founder.app in an active macOS GUI session (e.g. an Agent VM) through core actions,
#   edge cases, and the detached-popover Add Tags regression path. Exits non-zero if Founder
#   exits unexpectedly, logs a Rust panic / ObjC exception, fails an assertion, or writes a new
#   DiagnosticReport.
set -euo pipefail

APP=''
WORK=''
KEEP=0
CREATED_WORK=0

while (($#)); do
  case $1 in
    --app) APP=$2; shift 2 ;;
    --work) WORK=$2; shift 2 ;;
    --keep) KEEP=1; shift ;;
    -h|--help)
      sed -n '2,6s/^# \{0,1\}//p' "$0"
      exit 0
      ;;
    *)
      echo "unknown argument: $1" >&2
      exit 64
      ;;
  esac
done

if [[ -z $APP || ! -x "$APP/Contents/MacOS/founder" ]]; then
  echo "error: --app must point to a built Founder.app bundle" >&2
  exit 64
fi

if [[ -z $WORK ]]; then
  WORK=$(mktemp -d "${TMPDIR:-/tmp}/founder-smoke.XXXXXX")
  CREATED_WORK=1
else
  mkdir -p "$WORK"
fi
WORK=$(cd "$WORK" && pwd -P)

FIXTURE="$WORK/fixture"
STDERR="$WORK/stderr.log"
STDOUT="$WORK/stdout.log"
PID=''
CRASH_DIR="$HOME/Library/Logs/DiagnosticReports"
BEFORE_CRASHES="$WORK/crashes.before"
AFTER_CRASHES="$WORK/crashes.after"

cleanup() {
  local status=$?
  if [[ -n $PID ]] && kill -0 "$PID" 2>/dev/null; then
    kill "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
  fi
  if [[ -d "$FIXTURE/locked" ]]; then
    chmod 755 "$FIXTURE/locked" 2>/dev/null || true
  fi
  if ((KEEP == 0)); then
    if ((CREATED_WORK == 1)); then
      rm -rf "$WORK"
    else
      rm -rf "$FIXTURE" "$STDERR" "$STDOUT" "$BEFORE_CRASHES" "$AFTER_CRASHES"
    fi
  fi
  exit "$status"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  if [[ -s $STDERR ]]; then
    echo "--- stderr.log ---" >&2
    cat "$STDERR" >&2
  fi
  exit 1
}

assert_alive() {
  local step=$1
  if ! kill -0 "$PID" 2>/dev/null; then
    fail "Founder exited during step: $step"
  fi
}

list_crashes() {
  if [[ -d $CRASH_DIR ]]; then
    find "$CRASH_DIR" -maxdepth 1 -name 'founder-*.ips' -print 2>/dev/null | sort
  fi
}

# Build isolated fixture tree.
rm -rf "$FIXTURE"
mkdir -p "$FIXTURE/large" "$FIXTURE/locked" "$FIXTURE/café-🎉" "$FIXTURE/vanish"
printf 'hello founder\n' > "$FIXTURE/a-sample.txt"
printf 'unicode file\n' > "$FIXTURE/café-🎉/note-🚀.txt"
ln -s "$FIXTURE/does-not-exist.txt" "$FIXTURE/broken.txt"
printf 'secret\n' > "$FIXTURE/locked/inside.txt"
chmod 000 "$FIXTURE/locked"
for i in $(seq -w 1 2500); do
  : > "$FIXTURE/large/item-$i.txt"
done

list_crashes > "$BEFORE_CRASHES"

if pgrep -x founder >/dev/null 2>&1; then
  pkill -x founder 2>/dev/null || true
  sleep 0.3
fi

"$APP/Contents/MacOS/founder" "$FIXTURE" >"$STDOUT" 2>"$STDERR" &
PID=$!

# Wait for standard window.
WINDOW_READY=0
for _ in $(seq 1 40); do
  assert_alive "launch"
  if osascript -e 'tell application "System Events" to tell process "founder" to (count of (every window whose subrole is "AXStandardWindow")) > 0' 2>/dev/null | grep -q true; then
    WINDOW_READY=1
    break
  fi
  sleep 0.25
done
if ((WINDOW_READY == 0)); then
  fail "timed out waiting for Founder standard window"
fi
assert_alive "window-ready"

echo "[1/9] Navigate to fixture & Copy pathname (Cmd+Opt+C)"
osascript - "$FIXTURE" <<'OSA'
on run argv
  set targetPath to item 1 of argv
  set the clipboard to targetPath
  tell application "System Events"
    tell process "founder"
      set frontmost to true
      delay 0.3
      keystroke "g" using {command down, shift down} -- Go to Folder
      delay 0.4
      keystroke "v" using command down
      delay 0.25
      key code 36 -- Return
      delay 0.6
      keystroke "2" using command down -- List view
      delay 0.3
      key code 125 -- Down arrow -> selects first row ("a-sample.txt")
      delay 0.3
      keystroke "c" using {command down, option down}
      delay 0.3
    end tell
  end tell
end run
OSA
assert_alive "copy-pathname"
COPIED=$(pbpaste)
if [[ $COPIED != "$FIXTURE/"* ]]; then
  fail "expected copied pathname under $FIXTURE/, got: '$COPIED'"
fi
echo "  copied: $COPIED"

echo "[2/9] Duplicate, copy/paste, new folder, trash, undo/redo"
osascript <<'OSA'
tell application "System Events"
  tell process "founder"
    set frontmost to true
    delay 0.2
    keystroke "d" using command down -- Duplicate
    delay 0.5
    keystroke "c" using command down -- Copy
    delay 0.2
    keystroke "v" using command down -- Paste
    delay 0.5
    keystroke "n" using {command down, shift down} -- New Folder
    delay 0.4
    key code 36 -- Return to commit default folder name
    delay 0.4
    key code 51 using command down -- Move to Trash
    delay 0.5
    keystroke "z" using command down -- Undo
    delay 0.5
    keystroke "z" using {command down, shift down} -- Redo
    delay 0.5
  end tell
end tell
OSA
assert_alive "file-ops"

echo "[3/9] View modes (Icon/List/Column/Gallery) and chrome toggles"
osascript <<'OSA'
tell application "System Events"
  tell process "founder"
    set frontmost to true
    repeat with k in {"1", "2", "3", "4", "2"}
      keystroke (k as text) using command down
      delay 0.35
    end repeat
    keystroke "p" using {command down, shift down} -- Preview / Inspector
    delay 0.4
    keystroke "p" using {command down, shift down}
    delay 0.35
    keystroke "p" using {command down, option down} -- Path bar
    delay 0.3
    keystroke "/" using command down -- Status bar
    delay 0.3
    keystroke "/" using command down
    delay 0.3
    keystroke "s" using {command down, option down} -- Sidebar
    delay 0.3
    keystroke "s" using {command down, option down}
    delay 0.3
  end tell
end tell
OSA
assert_alive "views-and-chrome"

echo "[4/9] Quick Look open/close"
osascript <<'OSA'
tell application "System Events"
  tell process "founder"
    set frontmost to true
    key code 125 -- select an item
    delay 0.25
    key code 49 -- Space to open Quick Look
    delay 0.6
    key code 49 -- Space to close Quick Look
    delay 0.4
  end tell
end tell
OSA
assert_alive "quick-look"

echo "[5/9] Get Info, Settings, Tabs"
osascript <<'OSA'
tell application "System Events"
  tell process "founder"
    set frontmost to true
    keystroke "i" using command down -- Get Info
    delay 0.5
    keystroke "w" using command down -- Close Info
    delay 0.35
    keystroke "," using command down -- Settings
    delay 0.5
    keystroke "w" using command down -- Close Settings
    delay 0.35
    keystroke "t" using command down -- New Tab
    delay 0.4
    keystroke "w" using command down -- Close Tab
    delay 0.35
  end tell
end tell
OSA
assert_alive "info-settings-tabs"

echo "[6/9] Detached-popover Add Tags regression (off-screen row in large folder)"
osascript - "$FIXTURE/large" <<'OSA'
on run argv
  set largePath to item 1 of argv
  set the clipboard to largePath
  tell application "System Events"
    tell process "founder"
      set frontmost to true
      keystroke "g" using {command down, shift down}
      delay 0.4
      keystroke "v" using command down
      delay 0.25
      key code 36
      delay 0.8
      set w to first window whose subrole is "AXStandardWindow"
      keystroke "2" using command down
      delay 0.3
      key code 125 -- Select row 1
      delay 0.3
      set tagBtn to missing value
      repeat with b in (every button of toolbar 1 of w)
        set d to ""
        try
          set d to (description of b as text)
        end try
        set h to ""
        try
          set h to (help of b as text)
        end try
        set t to ""
        try
          set t to (title of b as text)
        end try
        if d contains "Tags" or h contains "Tags" or t contains "Tags" then
          set tagBtn to b
          exit repeat
        end if
      end repeat
      if tagBtn is missing value then error "Edit Tags toolbar button not found"
      click tagBtn
      delay 0.45
      if (role of (value of attribute "AXFocusedUIElement")) is not "AXTextField" then
        error "Add Tags popover did not focus tag editor text field on first open"
      end if
      key code 53 -- Escape closes popover
      delay 0.35
      key code 119 -- End scrolls row 1 off-screen
      delay 0.45
      keystroke "/" using command down -- Force repaint so host prunes detached tracker
      delay 0.35
      keystroke "/" using command down
      delay 0.35
      repeat 3 times
        click tagBtn
        delay 0.5
        if (role of (value of attribute "AXFocusedUIElement")) is not "AXTextField" then
          error "Add Tags popover did not focus tag editor text field after off-screen scroll"
        end if
        key code 53
        delay 0.8
      end repeat
    end tell
  end tell
end run
OSA
assert_alive "detached-popover-add-tags"

echo "[7/9] Go to Folder (unicode) and Search"
osascript - "$FIXTURE/café-🎉" <<'OSA'
on run argv
  set targetPath to item 1 of argv
  set the clipboard to targetPath
  tell application "System Events"
    tell process "founder"
      set frontmost to true
      keystroke "g" using {command down, shift down} -- Go to Folder
      delay 0.4
      keystroke "v" using command down
      delay 0.25
      key code 36 -- Return
      delay 0.5
      set w to first window whose subrole is "AXStandardWindow"
      if (title of w as text) does not contain "café" then
        error "Go to Folder did not open unicode directory: " & (title of w as text)
      end if
      keystroke "f" using command down -- Search
      delay 0.4
      keystroke "sample"
      delay 0.4
      key code 53 -- Escape
      delay 0.3
    end tell
  end tell
end run
OSA
assert_alive "go-to-folder-and-search"

echo "[8/9] Locked folder and externally deleted folder"
osascript - "$FIXTURE/locked" "$FIXTURE/vanish" <<'OSA'
on run argv
  set lockedPath to item 1 of argv
  set vanishPath to item 2 of argv
  tell application "System Events"
    tell process "founder"
      set frontmost to true
      set the clipboard to lockedPath
      keystroke "g" using {command down, shift down}
      delay 0.4
      keystroke "v" using command down
      delay 0.2
      key code 36
      delay 0.6
      set w to first window whose subrole is "AXStandardWindow"
      if (count of sheets of w) > 0 then
        key code 36 -- Dismiss permission-denied sheet
        delay 0.4
      end if
      set the clipboard to vanishPath
      keystroke "g" using {command down, shift down}
      delay 0.4
      keystroke "v" using command down
      delay 0.2
      key code 36
      delay 0.6
      set w2 to first window whose subrole is "AXStandardWindow"
      if (title of w2 as text) does not contain "vanish" then
        error "did not navigate to vanish folder; title is: " & (title of w2 as text)
      end if
    end tell
  end tell
end run
OSA
assert_alive "locked-folder"
rmdir "$FIXTURE/vanish"
sleep 0.8
assert_alive "external-folder-deletion"

echo "[9/9] Checking stderr and DiagnosticReports"
sleep 1.5
if grep -E 'panicked at|NSInvalidArgumentException|NSRangeException|uncaught exception|EXC_BAD_ACCESS|SIGABRT|SIGSEGV' "$STDERR" >/dev/null 2>&1; then
  fail "found crash/panic marker in stderr.log"
fi

list_crashes > "$AFTER_CRASHES"
NEW_CRASHES=$(comm -13 "$BEFORE_CRASHES" "$AFTER_CRASHES")
if [[ -n $NEW_CRASHES ]]; then
  fail "new DiagnosticReports detected: $NEW_CRASHES"
fi

echo "PASS: Founder smoke run completed with zero crashes and zero panics."
