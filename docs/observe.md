# Observe and watch: the wire format, v1

This is the contract for the UI observation service (epic #2112, this spec #2113): what simee's
`observe` and `watch` answer on Android and iOS, how a receiver applies a diff, and how AutoMobile reads
it. One resident reader per device produces it: on Android an `app_process` server holding
UiAutomation (#2104), on iOS an in-device accessibility helper (#2118). Nothing is installed in the
device or the app.

The first cut is Android's reader (#2104, PR #2124), which speaks this format itself since #2113:
`crates/sim-android/native/SimeeUi.java` sends v1 frames, and `crates/sim-core/src/a11y/wire.rs`
holds the typed frames, the hash and the receiver that applies diffs. [The Android reader
protocol](#the-android-reader-protocol-first-cut) describes the transport between them; [Gaps in the
first cut](#gaps-in-the-first-cut) lists what still differs from this page.

## Commands

The commands are `observe` and `watch`. They reach the CLI, the socket API and MCP through sim-api's
method table (#2121).

- `observe {device}`: one read of every window, answered as an observe frame ([The
  envelope](#the-envelope)). There is no fallback reader in v1: when the reader can't run, `observe`
  fails with one of the [error codes](#errors).
- `watch {device, cursor?, wait_ms?}`: a long poll on a cursor, the way `prefs_watch` works (see
  [Watching](#watching)). simee keeps the reader's stream; `watch` answers the frames after `cursor` at
  once if there are any, otherwise it waits up to `wait_ms` for the next one. simee never pushes to a
  client that didn't ask.
- Node actions are their own methods (#2115): `act {device, window, key, action, args}` runs an
  accessibility action on the node `key` of window `window`, and `global_action {device, action}`
  runs a global action (back, home, recents, notifications). They are specified for Android; what they
  do on iOS is not decided yet.

### Errors

`observe` and `watch` fail the way every sim-api method does, with an error whose message starts with
a code and a colon (`busy: ...`), so a client can tell the cases apart:

| Code | Meaning |
| --- | --- |
| `busy` | Another client holds the platform's accessibility connection (on Android, another UiAutomation client such as uiautomator or an AutoMobile accessibility service). |
| `not_booted` | The device isn't running, or hasn't finished booting. |
| `not_built` | The reader isn't built or can't be put on the device (on Android, its dex is missing or stale). |
| `unsupported` | This device has no reader yet (the platform, the OS version or the form factor). The message says what is missing. |
| `extract` | The reader ran but the read failed. The message carries the reader's reason. |

Bad parameters are the API's usual refusal and carry no code.

## The envelope

Every observe frame is one envelope:

| Field | Type | Meaning |
| --- | --- | --- |
| `wire` | integer | The format version: `1` for this page. |
| `frame` | string | `observe` (this envelope) or `diff` ([Diffs](#diffs)). |
| `platform` | string | `android` or `ios`. |
| `device` | string | The device as simee names it (the running emulator's serial, such as `emulator-5554`, or the simulator's UDID). |
| `epoch` | string | The reader instance: a value the reader picks when it starts, different on every start. `seq` is only meaningful within one `epoch`. |
| `seq` | integer | The reader's read counter. It grows by one per read within an epoch; a diff's `base_seq` names one. |
| `captured_ns` | integer | When simee received the read, on the host's raw monotonic clock (`sim_hostclock::mono_ns()`). |
| `device_uptime_ms` | integer | The device's uptime when the read ended (Android `SystemClock.uptimeMillis()`). |
| `source` | string | The reader: `uiautomation` (Android) or `axserver` (iOS). |
| `read_ms` | integer | How long the read took on the device. |
| `displays` | array | One `{id, width, height, scale, rotation}` per display that has windows (see [Bounds and scale](#bounds-and-scale)). |
| `focus` | object or null | `{window, node}`: the window id and node key with input focus, or null when no node has it. |
| `windows` | array | Every window on every display, topmost first (see [Windows](#windows)). |

## Bounds and scale

Every `bounds` is `{x, y, width, height}` in integer pixels of the window's display, the same space
`tap` takes and the same shape as `a11y_tree`'s bounds. A display's `width` and `height` are its size
in pixels as it is turned. `scale` is pixels per point.

- Android: pixels are the display's pixels. `scale` is the display's density in dpi divided by 160.
- iOS: pixels are the screen's framebuffer pixels. `scale` is `UIScreen.nativeScale`, which maps
  points to framebuffer pixels; it differs from `UIScreen.scale` under Display Zoom. The helper reads
  frames in points and converts each edge, not the size: `x = round(left * scale)`,
  `width = round(right * scale) - x`, and the same for `y` and `height`, where `round` rounds half away
  from zero. Neighboring boxes then stay touching after rounding.

Dividing a pixel box by `scale` gives points, within half a pixel of what the helper read.

`rotation` is how far the display's content is turned from the display's natural orientation, in
clockwise quarter turns, 0 to 3. The content turns the opposite way to the device: turning a phone a
quarter turn counterclockwise makes the content turn clockwise, which is `1`.

- Android: `Display.getRotation()`, the `Surface.ROTATION_*` constant (`ROTATION_90` is `1`).
- iOS: the interface orientation of the scene the windows are in (not the device orientation, which
  can be face up or locked): `portrait` 0, `landscapeRight` 1, `portraitUpsideDown` 2, `landscapeLeft`
  3 (`UIInterfaceOrientation.landscapeRight` is `UIDeviceOrientation.landscapeLeft`, the device turned
  a quarter turn counterclockwise).

## Windows

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | integer | The window's id, stable while the window lives. Node keys are unique within it. |
| `kind` | string | `app`, `system`, `keyboard`, `alert`, `status_bar` or `overlay`. |
| `pid` | integer or null | The owning process, when the platform says. |
| `app` | string or null | The package (Android) or bundle id (iOS) of the window's content. |
| `bounds` | object | The window's box, in pixels of its display. |
| `display` | integer | The id of the display the window is on, one of the envelope's `displays`. |
| `layer` | integer | The window's stacking layer, higher on top (Android `getLayer()`, iOS the window level). |
| `active` | boolean | The window the user is interacting with. |
| `focused` | boolean | The window has input focus. |
| `title` | string or null | The window's title, when the platform gives one. |
| `pip` | boolean | The window is in picture-in-picture. |
| `hash` | string | The window's structural hash (see [Hashing](#hashing)). |
| `root` | node or null | The window's tree; null when the window has no content to read (one being torn down). |

On Android the kind comes from `AccessibilityWindowInfo.getType()`: `TYPE_APPLICATION` is `app`,
`TYPE_INPUT_METHOD` is `keyboard`, `TYPE_SYSTEM` and `TYPE_SPLIT_SCREEN_DIVIDER` are `system`,
`TYPE_ACCESSIBILITY_OVERLAY` and `TYPE_MAGNIFICATION_OVERLAY` are `overlay`. Android has no window
type for a dialog or the status bar, so `alert` and `status_bar` need more than the type (see the gaps).
On iOS the helper's window levels decide it (#2118).

## Nodes

A node is `sim_core::a11y::A11yNode` (the schema `a11y_tree` answers, `docs/api.md` "Accessibility
tree"), with two additions:

- `key` (string): the node's identity, unique in its window and stable while the element lives, so a
  node that moves or changes its text is one update, not a removal and an addition.
- `native` (object): fields only one platform has. Android puts its flag names in `native.flags`; iOS
  puts its traits in `native.traits`.

An observe frame's nodes also carry `id`, the node's path from its window's root (`0`, `0.2.1`), and
`order`, its position in a depth-first, pre-order walk of its window, from 0. Neither is an identity
across reads: inserting one row changes the path and order of every node after it. So neither is sent
in a diff or hashed; a receiver derives both from the tree it holds. Bounds are pixels, as above.

### Keys

- Android: the source node id (`AccessibilityNodeInfo.getSourceNodeId()`, reached by reflection): the
  virtual descendant id in the high 32 bits and the view's accessibility id in the low 32, as
  unpadded lowercase hex (Java's `Long.toHexString`). An ordinary view has virtual id -1, so its key is
  16 digits starting `ffffffff` (`ffffffff0000002a`); a virtual child's is shorter (`30000002a`). When
  the id can't be read, the key is `p` and the node's path (`p0.1.2`). A key already used in the
  window gets `#1`, `#2`, ... appended.
- iOS: the accessibility element's identity if spike S3 (#2117) shows it stays stable across reads;
  otherwise the node's path, its role and its identifier together. This page is updated when S3 lands.

### Android text and content description

An Android node can have both text and a content description, and `A11yNode` has one `label`. `label`
and `value` follow `a11y_tree`'s rules (a text field's text is its `value`), and the raw strings are
also kept in `native`: `native.text` is `getText()` and `native.desc` is `getContentDescription()`,
each when not empty. A client that needs both reads them there.

### Android native fields

| `native` field | From |
| --- | --- |
| `flags` | the set flag names: `clickable`, `long_clickable`, `focusable`, `focused`, `accessibility_focused`, `scrollable`, `checkable`, `checked`, `selected`, `enabled`, `password`, `editable`, `visible_to_user`, `heading`, `important`, `multi_line`, `content_invalid`, `dismissable`, `context_clickable`, `screen_reader_focusable`, `showing_hint`, `text_entry_key` |
| `text` | `getText()` |
| `desc` | `getContentDescription()` |
| `class` | `getClassName()` |
| `resource-id` | `getViewIdResourceName()` |
| `package` | the node's package, else its window's |
| `state_description` | `getStateDescription()` (API 30+) |
| `error` | `getError()` |
| `pane_title` | `getPaneTitle()` (API 28+) |
| `tooltip` | `getTooltipText()` (API 28+) |
| `unique_id` | `getUniqueId()` (API 33+) |
| `range` | `{type, min, max, current}`; type 0 integer, 1 float, 2 percent |
| `collection` | `{rows, columns, hierarchical, selection_mode}` |
| `collection_item` | `{row, row_span, column, column_span, heading, selected}` |
| `input_type`, `live_region`, `max_text_length`, `drawing-order` | the numbers Android gives, when not 0 |

Actions are Android's names in snake case (`click`, `scroll_forward`, `set_text`). A custom action is
`custom:<label>`, or `custom:<id>` with the action's numeric id when it has no label.

## Hashing

Each window carries a hash so a receiver can check that the tree it built from diffs is the tree the
reader saw. A sender and a receiver written in different languages must get the same bytes, so the
input is defined to the byte.

**What is hashed.** A value built from the window:

- The window's `kind`, `pid`, `app`, `bounds`, `display`, `layer`, `active`, `focused`, `title`,
  `pip` and `root`. Not `id` (a window resent under its id hashes the same) and not `hash`.
- For each node, its `key`, `role`, `label`, `value`, `hint`, `identifier`, `bounds`, `enabled`,
  `focusable`, `focused`, `selected`, `checked`, `heading`, `actions`, `native` and `children` (the
  child nodes, in order, built the same way). Not `id`, `order` or a diff's `child_keys`.
- Only those fields: a field added later in v1 isn't hashed, so a receiver that doesn't know it still
  agrees. `native` is hashed whole, every member it holds.
- A member whose value is null is left out, so null and absent hash the same. An empty string, array
  or object is kept. The exception is a node's `children`: absent or null, it hashes as `[]`, the
  leaf a receiver rebuilds, so a sender may leave it off leaves.
- Numbers are the value a JSON parser reads from the text sent (the nearest IEEE 754 binary64), so a
  sender hashes what it writes, not a more precise value it holds in memory.

**The bytes.** The value is written depth first, each part as a one-byte ASCII tag and its payload:

| Value | Bytes |
| --- | --- |
| null (in an array) | `n` |
| false, true | `f`, `t` |
| number | `d`, then the binary64 value in 8 bytes, big-endian; `-0` is written as `0` |
| string | `s`, then its UTF-8 length in bytes as a 4-byte big-endian integer, then the UTF-8 bytes |
| array | `a`, then its element count as a 4-byte big-endian integer, then each element in order |
| object | `o`, then its member count (after nulls are left out) as a 4-byte big-endian integer, then each member, sorted by the bytes of its name's UTF-8: the name as a string, then the value |

There are no separators: every part's length is known from its tag, so the stream reads back one way.
Integers are numbers too (`1080` is the binary64 `1080.0`).

**The hash.** FNV-1a, 64 bits, over that byte stream, from the fixed standard offset basis
`0xcbf29ce484222325` with the prime `0x100000001b3`, never a per-process seed: for each byte,
`hash = (hash XOR byte) * prime` modulo 2^64. It is written as 16 lowercase hex digits, zero-padded.
The same tree gives the same hash on every host and in every process. Over the empty stream it is
`cbf29ce484222325`; over the one byte `a` (0x61), `af63dc4c8601ec8c`.

**Test vector.** This window (its `id`, `hash`, the root's `id` and `order`, and the null `pid` and
`value` are not hashed):

```json
{"id": 7, "kind": "app", "app": "é", "pid": null, "bounds": {"x": 0, "y": 0, "width": 2, "height": 1}, "active": true, "hash": "ignored",
 "root": {"key": "k", "id": "0", "order": 0, "role": "button", "label": "OK", "value": null, "children": []}}
```

is these 217 bytes, in hex:

```text
6f0000000573000000066163746976657473000000036170707300000002c3a97300000006626f756e64736f00000004
7300000006686569676874643ff000000000000073000000057769647468644000000000000000730000000178640000
00000000000073000000017964000000000000000073000000046b696e6473000000036170707300000004726f6f746f
0000000473000000086368696c6472656e610000000073000000036b657973000000016b73000000056c6162656c7300
0000024f4b7300000004726f6c657300000006627574746f6e
```

and its hash is `3abc1fd4a24b6e4b`. The hashes in the examples below are computed the same way.

AutoMobile's iOS hasher is the example of what not to do: it is seeded per process, stops at depth 15
and leaves bounds out, so two processes disagree and a moved element hashes the same.

The reader also keeps a second hash that leaves bounds out, to tell an animation (boxes move,
structure doesn't) from a change. That one is internal, never sent, and not bound by these rules.

## Diffs

A diff frame:

```json
{
  "wire": 1,
  "frame": "diff",
  "epoch": "9c41e07a5b2d3f18",
  "seq": 43,
  "base_seq": 42,
  "captured_ns": 918273912007311,
  "device_uptime_ms": 183669,
  "read_ms": 11,
  "windows": {
    "added": [],
    "removed": [],
    "changed": [{ "id": 12, "hash": "…", "ops": [{ "op": "update", "key": "…", "node": {} }] }]
  }
}
```

- `epoch`, `seq`, `captured_ns`, `device_uptime_ms` and `read_ms` describe the read the diff leads to,
  as in the envelope; `base_seq` is the read it starts from, in the same epoch.
- `windows.removed`: ids of windows that closed. Each window's nodes go with it.
- `windows.added`: whole windows, in the shape of the envelope's `windows`. An id the receiver already
  holds is a window sent whole again: it replaces the old one entirely.
- `windows.changed`: one entry per window that stays, `{id, hash, window?, ops}`:
  - `hash`: the window's hash after the change.
  - `window` (present only when one of the window's own fields changed): every field of the window
    except `id`, `hash` and `root`, plus `root`: the key of its root node, or null. It replaces all of
    the window's own fields; a field it leaves out is absent afterwards.
  - `ops`, applied in order:
    - `{op: "add", key, node}`: a node the window didn't have.
    - `{op: "update", key, node}`: a node the window has; `node` replaces every one of its fields, and
      a field it leaves out is absent afterwards.
    - `{op: "remove", key}`: the node is gone, and with it every node below it that nothing else
      still reaches (step 5d below). A sender sends one `remove` for the top of each removed subtree.
    - An op's `node` is the node's fields without `key` (the op's `key` is the node's key, given once),
      `id`, `order` or `children`, plus `child_keys`: the keys of its children, in order.
- `order` (every window id, topmost first), `displays` and `focus`, as in the envelope, each present
  only when it changed. Absent means unchanged. `focus: null` means no node has input focus now.
  `order` must be present whenever a window is added or removed.

Sending a window whole in `added` instead of as ops in `changed` is always allowed: when to do it
("changed too much") is the sender's choice, and a receiver accepts either form.

### Applying a diff

A receiver holds a frame: its epoch and seq, `displays`, `focus`, the window order, and per window its
own fields, its root key and its nodes by key, each with its fields and `child_keys`. It applies a diff
to a copy and keeps the copy only if every step passes. Any failed step refuses the whole diff: the
receiver keeps what it had and starts again from a fresh observe frame (`observe`, or `watch` without
a cursor).

1. The diff's `epoch` must be the frame's epoch and its `base_seq` the frame's `seq`.
2. The lists must not conflict: no id twice in `removed`, `added` or `changed`, and no id in more than
   one of them; within one window's `ops`, no key in more than one op.
3. Removed: each id must be a window the frame holds; it is dropped with its nodes.
4. Added: each window is stored whole, replacing a window with the same id if there is one.
5. Changed: each id must be a window the frame holds (one not removed or added in step 3 or 4). Then:
   1. `window`, when present, replaces the window's own fields and root key.
   2. Each op in order: `add` refuses a key the window has; `update` and `remove` refuse a key it
      doesn't have.
   3. After the window's last op (not after each op), walk the tree from the root key along
      `child_keys`. Every key reached must be a node the window holds, and no node may be reached
      twice (which refuses cycles and a node with two parents).
   4. Nodes the walk didn't reach are dropped: that is how a removed node's subtree goes.
6. Every added and changed window's hash, recomputed from what the receiver now holds, must equal the
   one the diff sent.
7. `order`, when present, must name every window held now exactly once. When absent, the windows held
   must be the ones the old order named.
8. `displays` and `focus` replace the frame's when present. A `focus` must name a window held and a
   node in it; every window's `display` must be one of the `displays`.
9. The frame takes the diff's `seq`, `captured_ns`, `device_uptime_ms` and `read_ms`.

Applying a diff to its base gives exactly the target frame.

## Watching

`watch` mirrors `prefs_watch`'s answer, `{cursor, frames, reset?, ended?}`:

- Without a cursor, it starts the device's feed (or joins it) and answers `{cursor, frames: [one
  observe frame]}`: the base to apply what follows to.
- With a cursor this feed gave, it answers the frames after it, oldest first, waiting up to `wait_ms`
  (at most 60000; 0 or absent answers at once) for one. Each is a diff frame whose `base_seq` is the
  previous frame's `seq`. `frames: []` means nothing changed in the wait. The answer's `cursor` is the
  one to pass next.
- A cursor the feed no longer holds (the feed restarted, the reader restarted under a new epoch, or
  the diffs after it were dropped) answers `reset: true` and `frames: [one observe frame]`: the
  receiver replaces what it had with it.
- `ended: true`: the feed has ended (the device stopped); a call without a cursor starts a new one.

A cursor is opaque: a client passes it back and never reads it. A client tells the two kinds of frame
apart by `frame`.

## Debounce

The reader's timings follow AutoMobile Android's `HierarchyDebouncer.kt`. It reads only while someone
watches, and only after an accessibility event:

1. An event marks a read pending. A pending read is scheduled after
   `max(5 ms, 250 ms - time since the last read started)`, and, while the screen counts as animating,
   no earlier than the end of the animation window. Events that come before it runs join it.
2. After a read, if its structural hash (bounds left out) is the same as the previous read's, the
   screen counts as animating, and the window ends 100 ms after that read; otherwise it doesn't count
   as animating. A read in which nothing changed at all counts as animating too; that only delays the
   next read.
3. A diff is sent only when the read differs from the last one sent, bounds included.

So the reader starts at most one event-driven read, and sends at most one unsolicited diff, every
250 ms. The one read outside that limit is the one a new watcher causes: the newcomer gets it whole and
the other watchers get a diff to it.

### iOS triggers and settling

The iOS reader (#2119, `sim_core::a11y::watch`, `sim_coresim::axwatch`) uses the same debounce, fed
by two trigger sources, and settles the screen before it reads:

- The helper's trigger stream: a pid-0 `AXObserver` on the system-wide element for notifications
  1000, 1001, 1005, 1017, 1021, 1072, 4002 and 5000 (spike S2, `docs/research/a11y-tree.md`). 1025 is
  left out (100+ in 6 s on an idle screen). A 1021 (an app resumed or suspended) counts only for an app
  on screen or one that was at the last 1021: background processes send several a second for about a
  minute after boot. A 4002 whose event is `RunLoopIsIdle` or `AnimationsNonActive` is an app
  answering the settle actions, never a trigger.
- simee's own calls on the device: the dispatcher pokes the device's watchers after every successful
  input-track or app-track call (`tap`, `swipe`, `type`, `launch`, `terminate`, `open_url`...), and
  `note_input` after a front end's own input, through `sim_core::a11y::watch::pokes`, a registry in the
  process (`simee serve`).

Settling follows the owner's decision C: by default a read waits until no trigger has come for 300 ms
(held back at most 2 s after the first), on top of the 250 ms interval and the animation window. When
the device's automation mode is already on, the helper instead runs the run-loop-idle (`0x7fa`) and
animations-done (`0x7fb`) actions on each app on screen and waits up to 1 s for their 4002 answers
and the quiet wait is skipped. simee never turns
automation mode on for this: toggled per settle it was unreliable, and it adds container nodes (spike
S4: Settings 134 to 167).

A change carries its causes: each trigger the read answered, once with its count, in the order first
seen (`{"source": "simee", "method": "tap", "count": 1}`, `{"source": "accessibility",
"notification": 1021, "name": "app_switched", "pid": 812, "count": 1}`). A read that found nothing
drops its causes. A static screen gets no read: there is no idle poll.

Seen on iPhone 17 simulators, iOS 26.5 and 27.2, automation off: a static Settings screen made no read
in 60 s; a tap through simee was a change; a tap and a home button press over HID
with nothing poked were caught by 1001 and 1021 (automation off sends no 4002 for touches; with it on,
`TouchEventsCompleted` came). In the first 20 to 45 s after a fresh boot the home screen really
changes (widgets fill in, SpringBoard's tree becomes readable, the clock's minute) and each is a change.

Watching has a cost on the device: a process that created a pid-0 `AXObserver` turns
ApplicationAccessibility and automation mode off when it exits, whoever turned them on (spike S4).

## Versioning

Every frame carries `wire`. Within version 1, changes are additive only: a new field, a new window
kind, a new `native` field, a new action name, a new error code. A receiver ignores fields it doesn't
know (they aren't hashed). Renaming, removing or changing the meaning of a field is version 2.

## Example: an observe frame

```json
{
  "wire": 1,
  "frame": "observe",
  "platform": "android",
  "device": "emulator-5554",
  "epoch": "9c41e07a5b2d3f18",
  "seq": 42,
  "captured_ns": 918273645501234,
  "device_uptime_ms": 183402,
  "source": "uiautomation",
  "read_ms": 18,
  "displays": [{ "id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0 }],
  "focus": { "window": 12, "node": "ffffffff0000002a" },
  "windows": [
    {
      "id": 12,
      "kind": "app",
      "pid": 4211,
      "app": "com.example.notes",
      "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
      "display": 0,
      "layer": 1,
      "active": true,
      "focused": true,
      "title": "Notes",
      "pip": false,
      "hash": "d580262fb682175d",
      "root": {
        "key": "ffffffff00000011",
        "id": "0",
        "role": "group",
        "label": null, "value": null, "hint": null, "identifier": null,
        "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
        "enabled": true, "focusable": false, "focused": false, "selected": false,
        "checked": null, "heading": false,
        "actions": [],
        "order": 0,
        "native": { "class": "android.widget.FrameLayout", "package": "com.example.notes", "flags": ["enabled", "visible_to_user"] },
        "children": [
          {
            "key": "ffffffff0000002a",
            "id": "0.0",
            "role": "text_field",
            "label": null, "value": "Groceries", "hint": "Title", "identifier": "com.example.notes:id/title",
            "bounds": { "x": 42, "y": 210, "width": 996, "height": 147 },
            "enabled": true, "focusable": true, "focused": true, "selected": false,
            "checked": null, "heading": false,
            "actions": ["focus", "click", "set_text"],
            "order": 1,
            "native": {
              "class": "android.widget.EditText",
              "resource-id": "com.example.notes:id/title",
              "package": "com.example.notes",
              "text": "Groceries",
              "flags": ["clickable", "focusable", "focused", "enabled", "editable", "visible_to_user"],
              "input_type": 16385
            },
            "children": []
          }
        ]
      }
    }
  ]
}
```

## Example: a watch answer with one diff

The user types one more letter into the title field above.

```json
{
  "cursor": "3:43",
  "frames": [
    {
      "wire": 1,
      "frame": "diff",
      "epoch": "9c41e07a5b2d3f18",
      "seq": 43,
      "base_seq": 42,
      "captured_ns": 918273912007311,
      "device_uptime_ms": 183669,
      "read_ms": 11,
      "windows": {
        "added": [],
        "removed": [],
        "changed": [
          {
            "id": 12,
            "hash": "67a307dec644e67d",
            "ops": [
              {
                "op": "update",
                "key": "ffffffff0000002a",
                "node": {
                  "role": "text_field",
                  "label": null, "value": "Groceriess", "hint": "Title", "identifier": "com.example.notes:id/title",
                  "bounds": { "x": 42, "y": 210, "width": 996, "height": 147 },
                  "enabled": true, "focusable": true, "focused": true, "selected": false,
                  "checked": null, "heading": false,
                  "actions": ["focus", "click", "set_text"],
                  "native": {
                    "class": "android.widget.EditText",
                    "resource-id": "com.example.notes:id/title",
                    "package": "com.example.notes",
                    "text": "Groceriess",
                    "flags": ["clickable", "focusable", "focused", "enabled", "editable", "visible_to_user"],
                    "input_type": 16385
                  },
                  "child_keys": []
                }
              }
            ]
          }
        ]
      }
    }
  ]
}
```

## Mapping to AutoMobile's node fields

CtrlProxy parity, the checked field mapping and the AutoMobile-side changes are in [AutoMobile on simee's observe and watch](automobile-observe.md).

AutoMobile's `ViewHierarchyNode` (its `src/models/ViewHierarchyResult.ts`) is flat on Android and
nests attributes under `$` from iOS CtrlProxy; its booleans arrive as the strings `"true"` and
`"false"`. A converter from this format fills it so:

| AutoMobile | From this format |
| --- | --- |
| `text` | Android: `native.text`. iOS: `label`, for every element (text fields included) |
| `content-desc` | Android: `native.desc` |
| `value` | `value` |
| `resource-id` | `identifier` |
| `class` | Android: `native.class`. iOS: a UIKit class name derived from `role` (`UIButton`, `UILabel`, `UITextField`) |
| `hint-text` | `hint` |
| `bounds` | `{left, top, right, bottom}` from `bounds`; on iOS divided by the window's display's `scale` to give points, then truncated toward zero to whole points as AutoMobile's runner does; on Android left in pixels |
| `clickable` | `"true"` when `actions` holds `click` or `native.flags` holds `clickable` |
| `enabled`, `focusable`, `selected`, `checked` | `"true"` when true; false and null leave the field out, except Android's `enabled` (only `"false"` is written) and `checked` (`"true"` or `"false"` when checkable); iOS leaves out `enabled` and `focusable` |
| `checkable` | `"true"` when `checked` isn't null |
| `scrollable` | `"true"` when `native.flags` holds `scrollable` or an action starts with `scroll` |
| `heading` | `"true"` when `heading` is true |
| `pane-title` | `native.pane_title` |
| `actions` | `actions` |
| `node` | `children`, converted the same way |
| `displayId` | the window's `display` |

AutoMobile's window info (`ViewHierarchyWindowInfo`) takes `id`, `layer` (its `windowLayer`),
`focused` (`isFocused`), `display` and the window's `kind` and `app`. AutoMobile's own bounds are
pixels on Android and points on iOS, so only iOS divides by the scale.

## The Android reader protocol (first cut)

How simee reaches the Android reader: `crates/sim-android/native/SimeeUi.java` (the server),
`crates/sim-android/src/ui.rs` (the client) and `crates/sim-core/src/a11y/wire.rs` (the frames, the
hash and the receiver). The frames on this socket are the v1 frames above; only the transport and the
reader's own replies are internal.

- Transport: the abstract socket `simee-ui`, reached by `adb forward tcp:0 localabstract:simee-ui`.
  A frame is a 4-byte big-endian length and that many bytes of UTF-8 JSON, both ways; a client
  refuses a frame over 64 MiB.
- Requests: `{"op": "observe" | "watch" | "unwatch" | "ping" | "release"}`.
- Answers: v1 observe and diff frames, told apart by `frame`, and the reader's own replies, told
  apart by `t`: `pong {up}`, `unwatched`, `released`, and `error {code, msg}` with `code` `busy`
  (another UiAutomation client holds the connection), `extract`, `timeout` (the watch thread didn't
  take a `watch`) or `bad_request`.
- The server fills every envelope field but the two only the host knows: the client stamps `device`
  (the emulator's serial) on each observe frame and `captured_ns` (`sim_hostclock::mono_ns()` when the
  frame arrived) on each observe and diff frame.
- `epoch` is 16 random hex digits the server picks when it starts; `seq` counts every read the
  process makes, so the reads a client sees can skip numbers.
- The server builds each node's and window's fields once and takes both the JSON it writes and the
  hash from them, so a window's `hash` is over exactly what is sent; `wire::window_hash` is the same
  hash in Rust.
- A diff sends a changed window as ops (adds and updates in pre-order, then one `remove` per removed
  subtree), or whole in `added` when it has more than 16 ops and more than half its nodes. `order` is
  sent whenever it changed or a window was added, sent whole or removed.
- The first `watch` answer is a whole observe frame; diffs follow. When a second client starts
  watching, the server reads again, sends the others a diff to that read, and sends the newcomer the
  read whole. `watch`, `unwatch` and a disconnect are handled on the server's watch thread, in order
  with its reads, so nothing follows `unwatched`. A client 16 diffs behind has them dropped and gets a
  whole frame once it reads again.
- A window on a display the reader can't describe (gone, or its reflection threw) is left out with
  that display; the other displays and their windows stay.
- The client keeps a `wire::Frame` and checks every whole frame as a diff's result is checked: its
  hashes, and that its focus and windows name what it holds and lists (steps 6 and 8). `Watch::next`
  gives either a diff, already applied, or a reset: a whole frame of another read that replaced what
  it held. The read it holds, resent (a resync on an unchanged screen, which carries the newer
  read's `device_uptime_ms` and `read_ms`), isn't a change and isn't reported. A diff the receiver
  refuses ([Applying a diff](#applying-a-diff)) makes it send `watch` again and skip diffs until the
  whole frame, which comes back as a reset; so does a whole frame the server sends on its own. A
  refused diff right after a reset ends the watch with an error.
- Debounce: as in [Debounce](#debounce) (`QUICK_MS` 5, `ANIMATION_MS` 100, `INTERVAL_MS` 250). Its
  structural hash is the window hash with every `bounds` left out, over the whole screen.

## Gaps in the first cut

Where the code and this spec still differ, or the spec leaves a choice open.

1. Window `kind` is never `alert` or `status_bar` on Android: they can't come from the window type
   alone, and the rule for them is undecided. A window type a later Android adds reads as `system`.
2. An Android window's `pid` is always null: AccessibilityWindowInfo doesn't give one.
3. Accessibility focus isn't in the envelope (`focus` is input focus); a node that has it lists
   `accessibility_focused` in `native.flags`. Where it goes is undecided.
4. The reader stops 56 levels below a window's root and leaves deeper nodes out (a node there is
   sent without its children): the Rust receiver parses with serde_json's nesting limit of 128,
   which a tree about 60 levels deep reaches. A deeper WebView or Compose tree is truncated, not
   refused, until a parser without that limit lands.
5. The cursor `watch {device, cursor, wait_ms}` isn't there: the reader pushes on a socket, and
   `sim_android::ui::Watch::next` gives the next diff or a reset. The API layer (#2121) owns the
   cursor and the [error codes](#errors) other than `busy` and `extract`.
6. iOS: the helper (#2118) and the watch loop (#2119) produce `ios_ax::Observation`s and changes
   with causes, not v1 frames yet; `source: "axserver"`, `native.traits` and the iOS key rule are
   unimplemented, and nothing calls the watch from the API (#2121). A read whose process failed (an
   app or SpringBoard whose accessibility server isn't loaded yet) is read again only at the next
   trigger.
7. The reader has five ops (`observe`, `watch`, `unwatch`, `ping`, `release`); `act` and
   `global_action` are #2115's work.
