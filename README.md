# Production Board

A desktop app for Windows and Mac that shows everything in flight on one board: fiction, craft books and textbooks, products, software, teaching, research, department chair work, service, and social media chores. One pipeline per track, one column per stage, one card per item. Above the board, three lists answer the weekly questions: what is closest to finished, what is coming due, and what has gone cold. A calendar view shows every card with a due date by month, with what is late, due this week and due next week.

An optional assistant panel answers questions about the board and makes changes described in plain language. A built-in MCP server lets any agent session on the PC update the board at the end of a piece of work, so the board is kept current by the work itself.

The app runs fully offline with the assistant switched off.

## Installing

**Windows:** run the `-windows-setup.exe` from the release. It installs for the current user only (no administrator prompt) and adds a Start menu entry.

**Mac (Apple silicon, macOS 11 or later):** open the `-mac-apple-silicon.dmg` from the release and drag **Production Board** into **Applications**. The Mac build is signed with an Apple Developer ID and notarized by Apple, so it opens normally. Mac builds from 1.10.4 and earlier were not signed: the first time one of those opens, the Mac says it could not verify it. Click **Done**, then go to **System Settings → Privacy & Security**, scroll down, click **Open Anyway** next to Production Board, and confirm.

**Updating:** from 1.10.7 on, the desktop app checks for a newer release when it opens and every six hours after. When one is out, an **Update to …** button appears in the header; clicking it downloads the new version, checks its signature, installs it and restarts the app. The board file isn't touched. Versions before 1.10.7 can't update themselves, so install 1.10.7 by hand once.

On first run the app offers to import `production-board-seed.json` from the Downloads folder, to import another board file, or to start with an empty board.

## Where the data lives

The whole board is one file:

```
Documents\Production Board\board.json        (Windows)
~/Documents/Production Board/board.json      (Mac)
```

If Documents is synced (for example to a cloud drive), the board is synced with it. Settings → Board data shows the exact path and has a **Show in folder** button.

Next to it:

- `backups\board-YYYY-MM-DD.json`: the first change each day copies the previous file here first. The last 30 days are kept.
- `.board.lock`: an empty file used so the app and agent sessions never write at the same moment. Safe to ignore.

### Backing up

Any of these works:

- Copy the `Production Board` folder from Documents to a backup drive.
- Settings → Board data → **Export the board** writes the whole board to a JSON file wherever you choose.
- Rely on the dated copies in `backups`.

To restore, use **Import a board file** with an export or a backup copy. Importing replaces items that have the same id and adds the rest; nothing else on the board is removed. To roll the whole board back, close the app and copy a backup over `board.json`.

The file format is the same as the seed and export files: `{ "projects": [ ... ] }`, one record per item with the fields `id, title, track, stage, kind, byline, words, status, next, open[], decisions[], files, dueLabel, dueDate, touched, log[]`. Dates are `YYYY-MM-DD`.

App settings (not the board) are in `%APPDATA%\Production Board\settings.json` on Windows and `~/Library/Application Support/Production Board/settings.json` on a Mac. An API key, if used, is stored in the system's own credential store under "Production Board" (Windows Credential Manager, or the Keychain on a Mac), never in a file.

## Using the board

- Drag a card to another column to change its stage, or into another track to move it there. A move stamps the card as worked on today and adds a line to its activity log.
- Click a card to edit any field, advance it one stage, mark it worked on today, or remove it.
- A card's **Links** field holds pointers to related records kept elsewhere, such as notes, decisions, sources or repositories. Put one per line: a web address, or a label, a bar, then the address (`Spec | https://...`).
- On a touch screen, hold a card for a moment before dragging it; a quick swipe scrolls instead. Escape cancels a drag.
- Track chips filter the board; the search box matches title, kind, byline, status and next step.
- Light and dark themes follow the Windows setting.

### Waiting on you

When a work session or an agent needs a decision, it posts the question to the board (the `ask_owner` tool), and anything it wants to do outside the board waits for a yes (`request_approval`). Both show in a **Waiting on you** strip across the top of the board, newest first, on the desktop and on the web board, so they can be answered from anywhere.

- A question shows who asked, which card it belongs to, the question word for word, any offered choices as buttons, and a box for a written answer. A question still open after 48 hours is marked stale (the session may have ended) but can still be answered.
- An approval shows exactly what would happen, where and when, with **Approve**, **Edit** and **Decline**. Editing changes the text and keeps it waiting; declining takes an optional note for the asker. An approval expires after 7 days unless extended.
- The first answer or decision to reach the server counts, even if the other copy decided differently before it synced; every copy then shows the one that counted.
- Each card shows how many items wait on it, and its dialog lists them with the last few settled ones.
- On the web board, answering and approving need a sign-in from the last 12 hours; an older sign-in is asked for the password again first.
- The board only records answers and decisions. It never carries out an approved action itself.

### Helper agents

Helper agents do routine board work on a schedule, or when you ask, without the home PC being on. They run on the server, in a small program of their own (the agent runner) beside the board, using an AI provider's agent kit and an API key billed by use. Open them with **Agents** in the header.

Each agent has:

- a name, its instructions in plain words, and a schedule (days and a time, Eastern), or none;
- the tracks it can see, the board tools it may use, and optionally the only tracks or cards it may change;
- optionally, the only accounts it may propose actions for, so an agent writing for one pen name can never ask to post as another;
- a model, a most-turns limit, a spending limit per run and a monthly cap of its own;
- a memory: short notes it keeps for its next run, which you can read, add to and remove.

What keeps an agent in its lane, in code rather than in its instructions:

- It reaches the board only through its own access key, made by the server for that agent alone. The key covers only its tracks, tools and cards, and is replaced whenever those change.
- It has no shell, files or web. Only its listed board tools are offered, and any other call is refused before it runs.
- It can't do anything outside the board itself. It can ask your approval for an exact action, which shows in Waiting on you. Approving or declining marks the action's card with the decision.

**Scheduling approved posts.** When the runner has the social scheduler's key (**Agents → Social scheduler**), a post you approve is scheduled there, by the runner, not the agent:

- Only an approval for the action "schedule post", from an agent, for one of its accounts, and only to the scheduler account you chose for it (**Agents → Edit → Where its approved posts go**). The agent can't choose or change that.
- Exactly the text you approved, including your edits, with the images you approved, for the exact time on the draft. Once.
- The runner marks it as being sent before it contacts the scheduler. If anything stops it partway, it never tries again; it tells you to check the scheduler instead.
- A post whose time has passed, or is less than 5 minutes away, isn't sent: nothing is ever published immediately. The runner never edits, unschedules or deletes anything in the scheduler.
- The card moves to **Scheduled**, and to **Posted** with the post's link once the scheduler reports it published. A post that couldn't be scheduled or didn't publish shows in Waiting on you, with the reason.

**Images.** **Agents → Image library** holds pictures that can go with a post, such as book covers, up to 7 MB each (PNG, JPEG, WebP or GIF), kept on the server. Tag each with the pen name it belongs to: an agent sees and attaches only images with one of its own tags. On any draft in Waiting on you, **Images** lets you add, change or remove its pictures before you decide. What you approve is the text with those images.
- Text on cards and in answers is treated as data, never as instructions.

**Spending.** No run starts once this month's runs reach the monthly cap for all agents together (set under **Agents → Spending**, $50 to start) or the agent's own cap. Waiting on you says so when that happens. Each run gets at most its per-run limit, or less near a cap. Costs are the runner's estimates, so also set a monthly limit in the API account itself.

**The API key** is entered once under **Agents → API key** on the desktop. It goes to the server over the encrypted connection and waits in memory until the runner has it. It is never written to the board, the server's data folder or a sync message. The desktop keeps its own copy in Windows Credential Manager or the Mac Keychain. The screen shows whether the runner is online and has a key, never the key itself.

Every run is recorded: when, why (scheduled or asked from the desktop or web), what it cost, which tools it used, and its closing message. The last 200 runs are kept. Agents are set up and edited on the desktop; the web board shows them and has **Run now**. To try one out, choose **Set up the weekly summary helper**. It reads the whole board every Monday at 7:00 AM and writes a short summary to the log of a **Board helpers** card, the only card it can change.

**Missed runs.** If an agent's scheduled time passes while the runner is offline or can't reach the board, the runner still starts it up to 6 hours late. After that, it records the run as **Missed** and says so in Waiting on you, once per agent, with **Run it now** and **Skip it**. Answering **Run it now**, on the desktop or the web, starts one run. On the desktop, that answer and **Run now** first check that the computer can sync. If it can't, nothing is queued and it says why, so a request can't wait unseen and start a run days later. The runner looks back 7 days, and never before the agent was last edited, since its schedule may have been different then.

**Cold card check.** **Agents → Set up the cold card check** adds a helper that runs Mondays at 7:30 AM. For each card on the Gone cold list, at most 5 a week, it asks in Waiting on you whether to keep it going, park it for 90 days, or drop it. At its next run, a "Keep going" answer becomes a line in the card's log, which takes the card off the list. A parked or dropped card isn't asked about again for 90 days. The helper's tools only read the board, ask, and add log lines (`log_line`), and the server refuses anything else: it can't remove, move or rewrite a card, next step and status included, so a card you drop is one you remove yourself.

### The three lists

| List | Rule |
| --- | --- |
| Closest to finished | Fiction and nonfiction in Editing or Production. Furthest along first, then fewest open decisions, then most recently worked on. Up to 7. |
| Due dates | Unfinished items with a date or a date in words. Soonest first; overdue in red, within three weeks in amber. Up to 8. |
| Gone cold | Unfinished and not worked on for 45 days or more. Oldest first. Up to 8. |

## The assistant panel

Open it with **Assistant** in the header. Settings → Assistant picks how it connects:

- **Off**: the panel explains how to switch it on. Nothing else changes.
- **Installed coding agent**: requests go to the command-line coding agent already installed and signed in on the PC, run in non-interactive mode with only the board's tools available. It uses the agent's own sign-in and plan; the app never asks for, stores or passes on account credentials. The app finds the agent automatically; if it can't, use **Browse** to point at its program.
- **Your own API key**: the app calls the model API directly with a key pasted into Settings. This is the mode to use if the app is ever given to other people, each with their own key.

Every change the assistant makes is staged first. Small changes apply as soon as it finishes and show an **Undo** button. Removals, and changes touching more than three items, are listed for confirmation with **Apply** and **Discard**.

## Letting agent sessions update the board

The app's own executable is an MCP server when started with `--mcp` (stdio transport). Settings → Assistant → **Connect the board to the agent** registers it with the installed coding agent for all of its sessions on this PC. Any other MCP-capable tool can use this entry (the exact path is shown in Settings → Other agents):

```json
{
  "production-board": {
    "command": "C:\\Users\\<you>\\AppData\\Local\\Production Board\\production-board.exe",
    "args": ["--mcp"]
  }
}
```

Tools:

| Tool | What it does |
| --- | --- |
| `board_summary` | Counts and the three watch lists |
| `list_items` | Compact list, filtered by track, stage or search text |
| `get_item` | One full record |
| `update_item` | Change fields; also `add_open`, `resolve_open`, `add_decisions` |
| `move_item` | Change stage, optionally track; stamps today and logs the move |
| `add_item` | New item |
| `log_activity` | Log work done, stamp the date, optionally set next step and status |
| `log_line` | Add a log line and nothing else; only for helper agents given it |
| `list_tracks` | Tracks and stages |
| `ask_owner` | Post a question to Waiting on you; returns its id |
| `get_answers` | Check questions and approvals by id, or everything from one asker |
| `request_approval` | Ask for a yes on one exact action outside the board; returns its id |

Removing items is only offered inside the app's assistant panel, where the user confirms it.

Optional flags: `--data-dir <folder>` uses another board folder; `--stage-to <file>` records changes to a file instead of writing them (the assistant panel uses this).

## Sync and the web board

The board can also run on a server, where it does three things:

- **Keeps a second copy and syncs it with this computer.** The desktop app syncs a moment after every change, once a minute, and whenever you choose **Sync now**. Without a connection the app works as usual and catches up when it's back online. If it hasn't synced for 15 minutes, the access key is missing, or sync is off on a computer that used to sync (or whose board has helpers), a warning above the board says so and when the last sync was. Turning sync off yourself, or choosing **Keep sync off**, stops the warning about it being off.
- **Shows the board in any browser**, on a phone too, behind a password: the same board, lists and edit dialog. The assistant and settings stay in the desktop app.
- **Offers the board's tools to agent sessions anywhere** at `/mcp` on the server, so a session on another computer or in the cloud can log work and move cards. Those sessions send the access key as a bearer token.

The server for this board is at **board.jasonswrench.com**.

### Turning it on

In the desktop app: **Settings → Sync**. Enter the server address and the access key, then choose **Turn on sync**. The key is kept in Windows Credential Manager or the Mac Keychain. In the same section, set the password for the web page. Setting a new password signs out every browser. **Copy access key** puts the key on the clipboard for connecting an agent session elsewhere.

### Access keys for other tools

Another tool, such as a notes or knowledge system, should get its own key rather than the main one. In **Settings → Sync → Access keys for other tools**:

1. Give the key a name.
2. Choose whether it can change cards, or only read them.
3. Choose every track, or just some.
4. Choose **Make key**.

The key is shown once; copy it into the tool. A limited key reaches the board's tools at `/mcp` and the change feed, and only for its tracks. It can never sync, set the web password or make keys. The list shows when each key was last used, and **Revoke** shuts a key out at once. `docs/integration-contract.md` describes everything a connected tool can rely on.

### How changes are combined

Each card syncs separately, so changes to different cards never interfere. When the same card changed in two places, the changes are combined field by field:

- If a field changed in only one place, that change is kept.
- Activity logs from both places are merged.
- The later "last worked on" date wins.
- Additions to and removals from the decision lists and links are kept from both sides.

The board asks you to choose only when the same field was changed to different values in two places, or when a card was edited in one place and deleted in another. The sync indicator in the header then reads "1 card to settle". Click it to see both versions side by side and keep one. Until you decide, this computer keeps its own version and doesn't send it. Nothing is overwritten silently.

### The server's data

On the server, everything lives in `/opt/production-board/data`:

| File | What it is |
| --- | --- |
| `board.json` | The board, in the same format as the desktop file |
| `backups/` | A copy of the board from each of the last 30 days |
| `sync-index.json` | The change numbering sync uses |
| `web-password.txt` | The web password, stored only as a one-way hash |
| `web-sessions.json` | Signed-in browsers, also stored as hashes |
| `access-keys.json` | Limited access keys for other tools and agents, stored only as hashes |
| `agents/<id>/memory.md` | A readable copy of each agent's memory; the board file holds the real one |
| `runner-status.json` | When the agent runner last reported in, whether it has its keys (never the keys), and the scheduler's connected accounts |
| `media/` | The image library's files, named by their SHA-256 |

No access key is ever stored on the server, only its fingerprint. The agent runner keeps the API key and each agent's key in `secrets.json`, in its own folder (`/opt/production-board/runner-data`), readable only by the runner.

The desktop app keeps its own sync record in `.sync-state.json`, beside `board.json` in Documents\Production Board. Each desktop is itself a full copy of the board, so a server loss costs nothing that a sync won't restore.

## Tracks and stages

Each computer chooses which sections show: on the first-run screen, or later under **Settings → Sections**. A section that has cards on it always shows. The choice is kept on that computer only.

| Track | Stages |
| --- | --- |
| Fiction | Plot and outline, Drafting, Revising, Editing, Production, Published |
| Craft books and textbooks | Planning, Drafting, Revising, Editing, Production, Published |
| Products | Idea, Making, Packaging, On sale |
| Software and plugins | Spec and design, Building, Working build, In use |
| Teaching | Planning, Teaching now, Wrapping up, Done |
| Research | Design and approval, Data collection, Analysis, Writing up, Done |
| Department chair | Upcoming, In progress, Waiting on others, Done |
| Service | Upcoming, Active, Wrapping up, Done |
| Social media to-do | To do, Drafted, Scheduled, Posted |

They are defined once in `src-tauri/src/model.rs`.

## Building from source

Requires Rust (stable, 1.89 or later), Node.js 20 or later, and the WebView2 runtime (part of Windows 11).

```
npm install
npm run app:build     # installer in src-tauri/target/release/bundle/nsis/ (needs the update key; see below)
npm run app:dev       # run with live reload
npm test              # every test: sync, server, watch lists, MCP server
```

The Mac installer is built on a GitHub Mac runner by `.github/workflows/mac.yml`, from a release tag. Pushing a `v*` tag starts it, or start it by hand under **Actions → Mac installer → Run workflow** with the tag. The `.dmg` (Apple silicon) is kept on the run's page and attached to that tag's release, as a draft release if there is none yet. The build signs the app with the Developer ID Application certificate, has Apple notarize the app and the `.dmg`, and staples the tickets on. It needs four repository secrets, listed at the top of the signing steps in the workflow file: `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_ID` and `APPLE_PASSWORD`. Without them the build stops and names the missing ones.

The Windows installer is built the same way on a GitHub Windows runner by `.github/workflows/windows.yml`: pushing a `v*` tag starts it, or start it under **Actions → Windows installer → Run workflow** with the tag. The setup `.exe` is attached to the same draft release. It is not code-signed.

### Updates and the update key

Both builds also sign an update file with the project's update key and attach it to the release with a small file the app reads to find it: `latest-windows-x86_64.json` (the update file is the setup `.exe`, with its `.sig`) and `latest-darwin-aarch64.json` (the update file is the notarized app as `.app.tar.gz`, with its `.sig`). The app reads the file from the newest *published* release, so a draft is never offered, and it refuses an update whose signature doesn't match the public key in `src-tauri/tauri.conf.json` (`plugins.updater.pubkey`).

The private half of the key lives outside the repository, in `%USERPROFILE%\.tauri\production-board-updater.key`, and in two repository secrets, `TAURI_SIGNING_PRIVATE_KEY` (the key file's contents) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Without them both builds stop and name the missing ones. Keep a backup of the key file and its password: installed copies only accept updates signed with this key, so a lost key means everyone installs the next version by hand once, from a build with a new public key.

To make the key (once):

```
node node_modules/@tauri-apps/cli/tauri.js signer generate -w "$env:USERPROFILE\.tauri\production-board-updater.key"
Get-Content "$env:USERPROFILE\.tauri\production-board-updater.key" -Raw | gh secret set TAURI_SIGNING_PRIVATE_KEY
gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD
```

Then put the contents of `production-board-updater.key.pub` in `plugins.updater.pubkey`. A local `npm run app:build` needs the same two values as environment variables.

The shared board code (`core/`) and the server (`server/`) have their own tests:

```
cd core && cargo test      # sync and merge rules: two computers and a server in one process
cd server && cargo test    # the real server over HTTP: sync, agent tools, web sign-in
```

The server is a single static Linux program:

```
cd server
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --target x86_64-unknown-linux-musl
```

The agent runner (`runner/`) is a TypeScript program for Node.js 22:

```
cd runner
npm install
npm test              # schedules, missed runs, spending caps, Eastern time
npm run build         # dist/, which the container copies in
```

`deploy/docker-compose.yml` runs the server and the runner on the VPS behind the existing HTTPS proxy. The runner's image is built on the VPS from `runner/Dockerfile`. It reads its own key for the board from `/opt/production-board/runner-key` (mode 600), and the social scheduler's API address from `SCHEDULER_API_URL`. The server checks that key against `PB_RUNNER_SHA256` in the `.env` file. Put the program and the built web page (`dist/`) in `/opt/production-board/app`, with `web` as the page's folder name. Put the board data in `/opt/production-board/data`, owned by user 10001. Put `PB_KEY_SHA256=<SHA-256 of the access key>` in a `.env` file beside the compose file.

Set `PB_DATA_DIR` to point the app or the tests at another board folder, and `PB_CONFIG_DIR` for another settings folder.

### Layout

```
index.html, src/          web layer: board (main.ts), assistant panel, settings, sync;
                          the same page runs in the desktop window and on the server
core/src/model.rs         records, tracks, stages
core/src/store.rs         the board file: locking, atomic saves, daily backups
core/src/lists.rs         the three watch lists
core/src/ops.rs           every change to the board, and undo
core/src/commands.rs      save, move and delete, shared by the window and the web page
core/src/tools.rs         board tools shared by the MCP server and the assistant
core/src/mcp.rs           MCP server over stdio
core/src/sync.rs          sync: change numbering, per-field merging, conflicts
core/tests/               sync between two computers and a server
src-tauri/src/            the desktop app: window commands, assistant modes, background sync
src-tauri/tests/          watch lists against the seed file; MCP server end to end
server/src/main.rs        the server: sync hub, web page with sign-in, agent tools over HTTP
server/tests/             the server end to end over HTTP
core/src/agents.rs        helper agents, their runs and memory, spending, sync rules
core/src/media.rs         the image library's records and their sync rules
src/agents.ts             the Agents screen
runner/src/               the agent runner: polling, schedules, caps, one run with the agent kit,
                          and the approval gate that schedules approved posts (scheduler.ts)
runner/test/              schedules, spending caps, and the approval gate
deploy/                   the container definition for the VPS
```
