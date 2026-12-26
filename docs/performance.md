# Performance

This page explains how the memory and speed figures in the
[README](../README.md) and on [flectar.com/mail](https://flectar.com/mail/) are
measured, and how to check them yourself.

## Results

Every app ran on the setup below with the same mailbox and window size.
Flectar Mail is `main` at 0a3bafbff, measured on 23 December 2026. The other
apps were measured on 22 and 23 December 2026, each in the newest version its
makers offered on 22 December.

### Memory

A fresh launch with the same HTML newsletter displayed, sampled 60 seconds after
launch. Each range covers two runs, and each percentage shows how much more
memory an app uses than Flectar Mail, comparing the means of those runs. Every
process an app starts is counted, and RSS is summed over them. An MB is a million
bytes. Windows Task Manager and `htop` count in MiB instead, 1.049 MB each, so
they show about 5% less.

| Memory (MB) | Private | Including code and libraries (PSS) | RSS | Processes | Renders email with |
| --- | ---: | ---: | ---: | ---: | --- |
| **Flectar Mail** | **13.8 – 13.9** | **52.8 – 52.9** | 60.5 – 60.7 | 1 | Blitz, CPU renderer |
| Geary 46.0 | 117.5 – 118.5 (+751%) | 292.0 – 293.1 (+454%) | 418.5 – 420.1 | 8 | WebKitGTK 2.54 |
| Evolution 3.56.2¹ | 181.3 – 182.2 (+1,210%) | 386.5 – 386.8 (+632%) | 670.5 – 671.5 | 12 | WebKitGTK 2.54 |
| Hyperbox 0.1.75 | 226.0 – 227.5 (+1,535%) | 410.4 – 412.2 (+678%) | 420.7 – 422.5 | 1 | litehtml |
| Nimbra 0.1.82 | 246.0 – 247.1 (+1,678%) | 498.6 – 499.2 (+844%) | 660.9 – 661.0 | 8 | WPE WebKit |
| Betterbird 153.9.0esr-bb15 | 246.1 – 250.7 (+1,691%) | 419.0 – 424.4 (+698%) | 569.7 – 575.2 | 3 | Gecko |
| Thunderbird 162.0 | 257.4 – 265.5 (+1,785%) | 438.4 – 446.9 (+738%) | 593.0 – 602.1 | 4 | Gecko |
| Mailspring 2.0.2 | 355.7 – 357.9 (+2,472%) | 603.5 – 605.1 (+1,043%) | 1118.7 – 1122.5 | 10 | Electron (Chromium) |
| Aerion 0.3.7 | 395.6 – 410.3 (+2,805%) | 628.8 – 647.7 (+1,108%) | 804.9 – 818.2 | 3 | WebKitGTK 2.54 |

1. Includes the evolution-data-server services it starts: 31.9 MB private and
   62.2 – 62.3 MB PSS. Evolution's own processes used 149.4 – 150.4 MB private
   and 324.2 – 324.6 MB PSS. GNOME desktops usually run these services already.

- **What each app keeps.** Flectar Mail, Nimbra, Thunderbird and Betterbird
  downloaded all 860 messages. By default Hyperbox keeps the last 14 days, here
  50 messages, and Geary the last two weeks, here 22.
- **Huge pages.** Debian lets the kernel give any app memory in blocks of 2 MiB,
  which count in full even if the app uses a part of them. Aerion had 82 and 101
  MB in such blocks. With them turned off it measured 342.9 – 343.9 MB private.
- **Engines and sandboxes.** Geary, Evolution and Nimbra ran WebKit with its
  sandbox, so `bwrap` and `xdg-dbus-proxy` are counted. Aerion starts WebKit
  without it. Hyperbox draws email with litehtml in its own process.
  Mailspring's count includes its `mailsync` process and Chromium's crash
  handler.
- **No graphics card.** The apps ran on a virtual screen that has no access to
  one, so each of them drew in software. Geary, Evolution, Aerion, Mailspring,
  Nimbra and Hyperbox loaded Mesa's software driver for it. Results on a desktop
  that uses its graphics card may differ, most of all for apps made for it.
- **Connections.** Thunderbird and Betterbird reached the test server over plain
  IMAP, all the other apps over TLS.
- **Folders.** All six folders were subscribed, so every client listed the same
  folders.
- **Fonts.** The test machine has 8 font faces; a desktop usually has hundreds.
  With a 358-face font set, Flectar Mail measured 14.6 – 14.9 MB private. The
  other apps weren't re-measured with it.

Geary and Evolution are the Debian 13 packages. Thunderbird, Betterbird,
Mailspring (`.deb`), Aerion (release tarball), Nimbra and Hyperbox (AppImages)
are the vendors' Linux builds. Each had a new profile and default settings.

### Speed

The median of five launches and of 12 clicks. Each percentage shows how much
longer an app takes than Flectar Mail.

| Time (ms) | Start to window | Start to mail list | Click to first change | Click to whole message |
| --- | ---: | ---: | ---: | ---: |
| **Flectar Mail** | 82 | **82** | 42 | **45** |
| Nimbra 0.1.82 | 184 | 247 (+202%) | 36 | 131 (+190%) |
| Geary 46.0 | 378 | 491 (+500%) | 37 | 265 (+489%) |
| Hyperbox 0.1.75 | 572 | 962 (+1,076%) | 49 | 59 (+31%) |
| Evolution 3.56.2¹ | 965 | 1065 (+1,202%) | 145 | 204 (+353%) |
| Betterbird 153.9.0esr-bb15 | 652 | 1147 (+1,302%) | 63 | 247 (+447%) |
| Aerion 0.3.7 | 718 | 1157 (+1,315%) | 62 | 258 (+474%) |
| Mailspring 2.0.2 | 1157 | 1172 (+1,333%) | 42 | 134 (+197%) |
| Thunderbird 162.0 | 669 | 1213 (+1,383%) | 67 | 257 (+470%) |

<details>
<summary>The fastest and the slowest</summary>

| Range (ms) | Start to window | Start to mail list | Click to first change | Click to whole message |
| --- | ---: | ---: | ---: | ---: |
| **Flectar Mail** | 73 – 96 | 73 – 96 | 27 – 70 | 32 – 70 |
| Nimbra 0.1.82 | 176 – 206 | 234 – 255 | 24 – 50 | 31 – 326 |
| Geary 46.0 | 368 – 383 | 483 – 508 | 19 – 50 | 253 – 284 |
| Hyperbox 0.1.75 | 545 – 603 | 806 – 1067 | 31 – 63 | 46 – 71 |
| Evolution 3.56.2¹ | 939 – 1068 | 1043 – 1154 | 137 – 176 | 187 – 225 |
| Betterbird 153.9.0esr-bb15 | 638 – 707 | 1100 – 1180 | 41 – 75 | 60 – 258 |
| Aerion 0.3.7 | 690 – 733 | 1130 – 1175 | 32 – 72 | 232 – 273 |
| Mailspring 2.0.2 | 1144 – 1192 | 1155 – 1192 | 32 – 64 | 120 – 161 |
| Thunderbird 162.0 | 645 – 714 | 1198 – 1291 | 48 – 83 | 62 – 271 |

</details>

- **Start.** The time from the launch until the screen first changes, and until
  the first rows of the mail list show their text. The mailbox was synced, and
  the program was in the page cache, as after an earlier launch.
- **Message.** The time from a click in the mail list until the reading pane
  first changes, and until the whole message is there and stays as it is. The
  clicks went to seven messages, one after the other and jumping around. The
  first click after a launch isn't among them, as Geary and Hyperbox open the
  newest message by themselves.
- **How exact it is.** Both are read from the screen, about every 17 ms at a
  launch and every 2 to 4 ms at a click. That treats every app alike and
  includes all it takes to get the picture onto the screen, but not the time a
  monitor needs to show it.
- **A list that fades in.** Hyperbox's list fades in, and counts as shown once
  its text can be read. The text has about 40% of its strength then and all of
  it 100 ms later.
- **Scroll bars** aren't looked at, as some still move or fade once the message
  is complete.
- **Message bodies.** Every app had opened the seven messages before, so none of
  them had to be downloaded. Nimbra and Mailspring load remote pictures by
  default, and the newsletters contain a tracking pixel on a host that doesn't
  exist. Nimbra shows an HTML message only after it has asked for its pictures,
  so its times include that lookup.
- **Conversations.** Aerion, Evolution, Mailspring and Nimbra open some of the
  seven messages as a conversation. Thunderbird shows a summary for them instead
  of a message, so its list was set to **Unthreaded** for the clicks.
- **First window.** Mailspring shows its window only once everything in it is
  ready. Aerion starts with an empty window and a splash screen.

### At rest

What the apps do while nobody uses them, over 60 seconds with the newsletter
displayed. Each range covers two runs. The processor leaves its sleep for every
wakeup, which costs a laptop battery.

| At rest, per second | Processor time (ms) | Wakeups |
| --- | ---: | ---: |
| **Flectar Mail** | **0.08 – 0.08** | 0.7 – 0.7 |
| Geary 46.0 | 0.42 – 0.55 | 0.4 – 0.4 |
| Evolution 3.56.2¹ | 0.47 – 0.51 | 0.3 – 0.3 |
| Aerion 0.3.7 | 1.21 – 1.22 | 6.7 – 7.6 |
| Betterbird 153.9.0esr-bb15 | 2.62 – 2.65 | 8.3 – 8.4 |
| Hyperbox 0.1.75 | 2.70 – 3.01 | 6.5 – 6.8 |
| Thunderbird 162.0 | 3.22 – 3.50 | 10.9 – 11.6 |
| Nimbra 0.1.82 | 4.58 – 4.78 | 64.0 – 64.0 |
| Mailspring 2.0.2 | 95.85 – 101.09 | 507.9 – 508.1 |

- **Mailspring** keeps drawing a loading sign over an open message that nobody
  can see, as it's fully transparent. With no message opened it used 3 ms a
  second.
- **Nimbra** has a timer that wakes it up every 16 ms.
- **Hyperbox** looks for mail once a minute and draws its window again, which is
  most of what it uses. Its figure differs from minute to minute.
- **Flectar Mail** asks GitHub once a day whether a newer version is out. It had
  already done so on the day of the runs, so they don't include it.

### Flectar Mail in other states

The same machine and mailbox, before and after the changes in
[#191](https://github.com/flectar/mail/pull/191),
[#192](https://github.com/flectar/mail/pull/192) and
[#194](https://github.com/flectar/mail/pull/194) on 5 November 2026, and on
three later days. Each figure is private memory from one run, or a range over
two.

| Flectar Mail (MB) | Before | After | 24 November | 11 December | 23 December |
| --- | ---: | ---: | ---: | ---: | ---: |
| Welcome screen, no account | 8.6 | 8.3 | 10.3 – 10.3 | 10.2 – 10.2 | 8.1 – 8.1 |
| Inbox and newsletter, as in the results above | 19.4 – 19.5 | 18.0 – 18.2 | 20.6 – 20.7 | 19.1 – 19.1 | 13.8 – 13.9 |
| The same at display scale 2 | 27.4 | 21.8 – 21.9 | 24.5 – 24.6 | 23.1 – 23.1 | 17.0 – 17.2 |
| First sync, inbox list, 60 s after the last write | 21.2 | 15.4 | 17.8 – 17.8 | 18.1 – 18.1 | 14.5 – 14.5 |
| First sync with the newsletter open, 60 s after the last write | 26.5 | 21.5 | 21.6 – 21.6 | 20.5 – 20.6 | 16.6 – 16.6 |

- **Since 5 November**, new features have made the program and its idle heap
  larger. The 24 November column shows the result, which includes the 0.6 MB
  that [#487](https://github.com/flectar/mail/pull/487) freed.
- **In December** Flectar Mail got one message list and one reading pane for all
  its layouts, smaller message tiles, less code for its interface and background
  tasks that need less memory while they wait. The last column shows the result.
- **After a sync**, SQLite's page caches stay full and the allocator keeps the
  pages they freed. Flectar Mail now releases both once its mail core has been
  quiet for 10 seconds, and again after you leave Mail, Calendar, Files or
  Contacts for another product.
- **Huge pages.** Debian, Arch and openSUSE let the kernel back any program's
  memory with 2 MiB pages. A kernel thread that visits every program in turn
  then rebuilt the heap from such pages, and with them came back every page the
  app had just returned: left alone after a first sync with the newsletter open,
  private memory went from 20.8 to 24.9 MB. The heap now asks for small pages
  after every trim ([#726](https://github.com/flectar/mail/pull/726)). With the
  kernel made to rebuild the heap at once, the build before that change went
  from 20.7 – 21.0 to 23.7 – 25.4 MB and the build with it stayed at 20.7 – 20.8
  MB. With five accounts the same test took the build before it from 23.7 – 24.3
  to 32.8 – 33.8 MB and left the build with it at 24.0 MB. Ubuntu and Fedora use
  huge pages only where a program asks for them.
- **Display scale** changes the message tiles: the email body is drawn at the
  screen's physical resolution, in tiles of 256 device rows with one tile of
  overscan above and below the viewport. They are stored as RGB, without the
  alpha byte. The newsletter's tiles take 1.4 MB at scale 1 and 3.5 MB at scale
  2.
- **Threads.** The D-Bus connection for the tray no longer starts a Tokio
  runtime with one idle thread per CPU core: the idle app ran 11 threads instead
  of 22 on the test machine, which has 12 CPU threads, and runs 12 now.
- **Low memory.** When the system reports memory pressure, Flectar Mail drops
  what it can rebuild, such as message tiles outside the viewport, image caches
  and SQLite's page caches, and returns the freed memory
  ([#201](https://github.com/flectar/mail/pull/201)). Measured on that pull
  request's build with the newsletter open, a low-memory warning from the
  desktop portal took private memory from 18.4 to 17.0 MB within five seconds.

On Windows 11, with 7 real accounts and about 69,000 unread messages, Task
Manager's **Details** tab showed, before these changes:

| Flectar Mail (MB) | Private working set | Working set | Commit size |
| --- | ---: | ---: | ---: |
| Window open, idle | 39.6 | 67.6 | 56.3 |
| Closed to the tray | 4.4 | 8.7 | 51.8 |

On 12 December 2026, a GitHub x64 Windows runner measured the welcome screen,
with no account, the same way as the Linux figures. Each run was a fresh launch
with the window at 1320 × 800 and scale 1, sampled 60 seconds after launch. The
window was then minimized and sampled again 15 seconds later, once Flectar Mail
had trimmed its working set. This build uses the segment heap
([#195](https://github.com/flectar/mail/pull/195)) and decommits free heap
memory when it trims ([#191](https://github.com/flectar/mail/pull/191)). Each
range covers two runs.

| Flectar Mail (MB) | Private working set | Working set | Commit size |
| --- | ---: | ---: | ---: |
| Welcome screen, x64 | 14.6 – 14.6 | 71.8 – 71.8 | 14.3 – 14.3 |
| The same, minimized | 0.5 – 0.5 | 1.1 – 1.1 | 16.4 – 16.5 |

The first minimize adds about 2 MB to the commit size, and three more
minimize and restore cycles added nothing. The runners have no GPU, so Windows
presents the window through WARP, its software renderer, which runs inside the
app's process. On a machine with a graphics card its driver does that instead,
and the figures may differ.

The README's charts are drawn from the Memory, Speed and At rest tables by
`scripts/generate-performance-charts.py`, so run it after changing them. The
README's headline and summary stay above the figures, with about 20 MB of
private memory and about 60 MB with code and libraries. The runs in the Memory
table measured 13.8 – 13.9 and 52.8 – 52.9 MB, and the headline leaves room for
a screen at scale 2, which takes 17.0 – 17.2 MB, and for a first sync, which
takes 16.6 MB.

## What the numbers mean

| Metric | Counts | Where you see it |
| --- | --- | --- |
| Private memory | Memory that belongs to the app alone and isn't backed by a file: heap, caches, stacks. Adds up correctly across processes. | Windows Task Manager's **Memory** column (private working set); GNOME System Monitor's **Memory** column (RSS minus shared); `RssAnon` on Linux |
| PSS | Private memory plus the app's code and libraries mapped from disk, with shared pages split between the processes that use them | Plasma System Monitor's **Memory** column, `smem`, `/proc/<pid>/smaps_rollup` |
| RSS | Every resident page, shared libraries in full. Summed over several processes, it counts shared pages more than once. | `top`, `htop` (RES) |

Much of Flectar Mail's RSS is its own executable: about 29 MB of code and
read-only data mapped from disk. Those pages are clean, so the system can drop
them under memory pressure and read them back later.

Linux maps a file 64 KiB at a time around each page that's touched, so RSS and
PSS also count code that never runs. The Linux packages therefore keep the code
the app uses together ([#1465](https://github.com/flectar/mail/pull/1465)). The
same build measured 113.9 MB RSS with the code in its usual order and 55.5 –
55.6 MB with the new one, and its private memory stayed the same.

### Why Windows shows less than Linux

- **Different columns.** Task Manager's **Memory** leaves out program code,
  while `htop` (RSS) and Plasma System Monitor (PSS) count the 29 MB executable.
  Compared like for like, the large Windows mailbox uses more private memory
  (39.6 MB) than the one-account Linux test (13.8 – 13.9 MB).
- **The tray trim.** When the window closes to the tray, or stays minimized for
  10 seconds, Flectar Mail releases its rendering buffers and, on Windows,
  empties its working set. Windows moves those pages to its standby list, so the
  working set drops to a few MB while commit size, the memory still allocated,
  barely moves. When the window reopens, the pages usually come straight back
  from RAM. Linux has no equivalent: closing to the tray frees the window's
  memory, but the program's code stays resident, and minimizing changes little.

## How to measure

Keep everything but the app identical: machine, account, mailbox, window size
and renderer. Use the same state every time: a fresh launch, the inbox open, a
message displayed and no interaction for 60 seconds. Repeat each measurement at
least twice.

### Linux

```sh
scripts/generate-benchmark-mailbox.py ~/bench/Maildir   # test mailbox; serve it over IMAP
scripts/memory-snapshot.py "$(pidof flectar-mail)"
scripts/memory-snapshot.py --exe-dir /opt/thunderbird   # every process of an app
scripts/memory-snapshot.py --idle 60 "$(pidof flectar-mail)"   # what it does at rest
```

Times are read from the screen of an X server such as Xvfb, with a window
manager and nothing else on it. Give the script the places of your window, in
pixels of the screen.

```sh
scripts/measure-speed.py start --list 660,255,280,165 -- flectar-mail
scripts/measure-speed.py click 800,290 --area 980,186,628,752
```

Launch each app once before you time it, and time it only while the machine has
nothing else to do.

### Windows

In Task Manager, open **Details**, right-click a column header and choose
**Select columns**. Add **Memory (private working set)**, **Working set
(memory)** and **Commit size**. For an app with several processes, add up all of
them; the **Processes** tab groups them for you.

Keep the window open while you read the numbers. After Flectar Mail has been
minimized for 10 seconds, or closed to the tray, it releases its rendering
buffers and trims its working set, so Task Manager then shows the background
figure. Commit size counts all the private memory the app has committed,
whether or not it is in RAM at that moment, so it doesn't drop after a trim.

### macOS

Activity Monitor's **Memory** column shows the physical footprint, which also
counts window surfaces held for the display, so it reads higher on Retina
screens. `footprint <pid>` or `vmmap --summary <pid>` gives the breakdown.

## Test setup

- **Flectar Mail:** CI AppImages with the default CPU renderer. "After" is
  `main` at 51c6aed with #191, #192, #194 and #195 merged; "before" is 81d125b,
  the same code as `main` before them. The 24 November figures are `main` at
  791cf6b, the 11 December figures `main` at 8ed2e99 and the 23 December figures
  `main` at 0a3bafbff. The optional GPU renderer uses more memory and isn't
  covered here.
- **Other clients:** the versions and builds listed under Results.
- **System:** Debian 13, Linux 6.12, x86-64. Xvfb at 1920 × 1080 with
  Openbox, and every window at 1320 × 800 and scale 1. The scale-2 runs used a
  second Xvfb screen at 3200 × 2000.
- **Mailbox:** Dovecot 2.4.1 on the same machine, serving the Maildir written by
  [`scripts/generate-benchmark-mailbox.py`](../scripts/generate-benchmark-mailbox.py).
  It has 600 Inbox, 200 Archive and 60 Sent messages. About 45% are HTML
  newsletters, 20% short HTML notifications and 35% plain-text conversations,
  some with PDF attachments.
- **Windows:** Windows 11 with 7 real accounts and about 69,000 unread
  messages, read from Task Manager's Details tab with the window open and again
  after closing it to the tray.
- **Windows runner:** GitHub's `windows-2025` runner (Windows Server 2025 on a
  Xeon Platinum 8573C, 2 cores, 4 threads and 16 GiB), with the screen at
  1920 × 1080 and scale 1 and no GPU.
  The build is the CI package of the last commit of
  [#772](https://github.com/flectar/mail/pull/772), whose files match `main` at
  d7b52de, with the default CPU renderer. The script read the same counters as
  Task Manager's Details tab.
