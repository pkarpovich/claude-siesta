# claude-siesta

claude-siesta parks idle Claude Code sessions in agterm: it kills a claude that has been idle for hours and leaves a tiny placeholder in its pane that brings the conversation back with one key.

Every agterm session on the MBP runs an interactive Claude Code TUI, and none of them ever exit. Measured 2026-09-27: 40 claude processes, 7.8 GB RSS in total, swap at 11.1 of 12 GB, and 29 of the 32 sessions running a live claude had been idle for more than 24 hours. An agterm restart makes it worse, because every session's restore line is `claude --resume <conv>` and all of them start at once.

A Claude Code conversation is fully persisted in its transcript, and `claude --resume <conv>` brings it back at the same point. So an idle claude costs about 200 MB for nothing, while the placeholder that replaces it costs about 3 MB.

The full design, and the reasoning behind every decision, is in `docs/plans/completed/20260928-claude-siesta-v1.md`; the coding conventions are in `CLAUDE.md`.

## How it works

- `claude-siesta daemon` runs as a launchd agent and polls agterm every `poll_interval`. A session whose claude has been idle for `park_after` is **parked**: its claude is killed (SIGTERM, SIGKILL after 5 s), the session's restore line is pinned to `claude-siesta`, and ` claude-siesta` is typed into the pane once it is back at the fish prompt.
- `claude-siesta` with no arguments is the **placeholder**: a small full-screen view showing the session name, the working directory, the conversation id, how long it has been idle, when it was parked and the start of the last assistant message. Resuming `exec`s `claude --enable-auto-mode --resume <conv>` (with `CLAUDE_CODE_NO_FLICKER=1`, plus `CLAUDE_CONFIG_DIR=$HOME/.claude-work` for the `work` profile) in the conversation's cwd, in the same pane and the same process. `claude` is found on the pane's PATH; if it cannot be run, the error is printed and the pane is left at the fish prompt.
- Because the restore line is pinned to `claude-siesta`, a parked session comes back as a placeholder after an agterm restart instead of a live claude. After a resume, Claude Code's own hooks re-pin the restore line to `claude --resume <conv>`. The pin applies in agterm's Fresh shells and Re-run commands modes. In Live sessions mode agterm accepts it but does not use it: the placeholder keeps running in the pane's zmx daemon across an agterm restart.

Idle is measured from the timestamp of the last assistant message in the transcript, not from the file's mtime: Claude Code appends bookkeeping records with no dialogue behind them. When the transcript has no assistant message, the cc-map entry's `ts` is used. When the placeholder resumes a session it records the time in `<session-id>.resumed` in the state directory, and idle is measured from that time when it is later, so a session that was just resumed is not parked again on the next tick before anyone writes in it. The cc-map `ts` is not used for this: Claude Code's SessionStart hook rewrites it whenever claude starts, including every relaunch after an agterm restart, which would restart every live session's idle clock.

A session is parked only when all of these hold, checked in this order: its main pane's foreground is a claude; the session has no split pane, shown or hidden (cc-map keeps one entry per session, so in a split its pid may be the other pane's claude); it has a cc-map entry with a conversation and a pid; that pid is still a live claude (guards against a recycled pid); the pane keeps a shell once claude exits, judged from claude's parent process: a login or interactive fish, or fish running agterm's Live sessions payload that ends with `exec '…/fish' -il` (a session created with `agtermctl session new --command` closes when its claude exits, and anything not recognised counts as closing); agterm does not report the agent as working (`status active`); the session is not flagged; it is not the selected session of its window; it has been idle for at least `park_after`. A manual `park` skips the last two checks.

Right before the kill the session is read from agterm again and the checks are repeated, so a session that was selected or started working while the tick was running is left alone. If the pane is not back at the fish prompt within 5 s of the kill, or an agtermctl call fails after it, the park is logged as `park-failed` with the step name and the pane stays at a plain fish prompt with claude stopped; the next tick leaves it alone. Type `claude-siesta` in it to get the placeholder, or `claude --resume <conv>` to go straight back.

There is deliberately no sidebar marker: the daemon never sets a status, color, background or context on a session. The placeholder in the pane is the marker, and a `completed` status would make agterm's attention navigation walk every parked row.

## Resuming

In the placeholder pane, press **Enter** or **Space**, or click anywhere in the pane. `q` or `Esc` leaves the placeholder for a plain fish prompt without resuming; the session stays parked (its state file and restore line are kept, the placeholder pid is cleared), and running `claude-siesta` in the pane brings the placeholder back. Outside an agterm session, or in a session with no cc-map entry, the placeholder prints why and exits 1.

From any other shell, `claude-siesta resume <id|prefix>` sends SIGUSR1 to that session's placeholder, which resumes the same way. `claude-siesta resume --wait <id|prefix>` then waits until the resumed claude can take a message from another session: Claude Code has registered it under its own name in `~/.claude/sessions/<pid>.json` (a resumed session is first registered under a temporary derived name such as `claude-siesta-69`) and its messaging socket accepts a connection. It exits 0 when that holds, 124 after 20 s without it, and 1 when the resume itself fails or the process exits.

## Waking a parked session from another agent

A parked session has no claude, so `ListAgents` does not show it and a `SendMessage` to its name fails. Two Claude Code hooks hide that from other agents:

- `claude-siesta hook send` (PreToolUse on `SendMessage`) reads the hook input, takes `tool_input.to` and, when no live session has that name and exactly one parked session does, resumes it and waits as `resume --wait` does, so the message is delivered. A parked session's name is the one Claude Code shows other sessions, read from its transcript: the last `agent-name` or `custom-title` record, else the last `ai-title`. A live or unknown name returns at once. The hook always exits 0 and prints nothing, so it never blocks the call.
- `claude-siesta hook list` (PostToolUse on `ListAgents`) adds the names of the parked sessions to the agent's context, saying that a `SendMessage` wakes them. Names shared with a live session or with another parked session are left out, since a message to them would not wake one session.

Add them to `~/.claude/settings.json`, and to `~/.claude-work/settings.json` for the `work` profile:

```json
"hooks": {
  "PreToolUse": [{"matcher": "SendMessage", "hooks": [{"type": "command", "command": "/opt/homebrew/bin/claude-siesta hook send", "timeout": 30}]}],
  "PostToolUse": [{"matcher": "ListAgents", "hooks": [{"type": "command", "command": "/opt/homebrew/bin/claude-siesta hook list", "timeout": 10}]}]
}
```

## Commands

```
claude-siesta                      the placeholder (run inside an agterm pane)
claude-siesta daemon               the poll loop (what launchd runs)
claude-siesta park <id|prefix>     park one session now
claude-siesta resume <id|prefix>   resume one parked session from another shell
claude-siesta resume --wait <id|prefix>
                                   resume it and wait until other sessions can message it
claude-siesta hook send            Claude Code PreToolUse hook for SendMessage: wake the parked target
claude-siesta hook list            Claude Code PostToolUse hook for ListAgents: name the parked sessions
claude-siesta status               one row per mapped session: name, conv, idle, state, last log action
claude-siesta install              write and load the launchd agent for this binary
claude-siesta uninstall            unload the agent and remove its plist
```

`<id|prefix>` is matched case-insensitively against the start of the session ids in every open agterm window; zero or several matches is an error that names the candidates. A usage error exits 2, any other failure exits 1.

`park` refuses a session that is not a mapped, live claude, one whose pane would close with claude, or one that is flagged or whose agent is working, and prints the reason (`not-claude`, `not-mapped`, `pid-not-claude`, `pane-closes`, `agent-working`, `flagged`). It parks the selected session and ignores `park_after`.

`status` prints `live` for a session whose foreground is claude, `parked` for one running the placeholder or holding a state file, and `shell` otherwise.

## Configuration

`$HOME/.config/claude-siesta/config.toml`, optional, both keys optional:

```toml
park_after = "2h"
poll_interval = "10m"
```

- `park_after` (default `2h`): how long a claude must be idle before the daemon parks it.
- `poll_interval` (default `10m`): how often the daemon looks at agterm.

A duration is a positive integer followed by `s`, `m`, `h` or `d`. An invalid value or an unknown key stops the daemon and `park` with an error that names the key (exit 2); it is never replaced by a silent default. Under launchd a broken config makes the daemon exit and restart every 30 s, with the error in `$HOME/Library/Logs/claude-siesta/claude-siesta.err.log`. The placeholder never reads the config, so a broken file never blocks a resume.

## Files

Read:

- `$HOME/.local/state/agterm/cc-map/<SESSION-ID>`: one JSON file per agterm session with the conversation id, profile, cwd, last-write time and claude pid. claude-siesta only reads these, never writes or deletes them.
- `$HOME/.claude/projects/*/<conv>.jsonl` (profile `personal`) and `$HOME/.claude-work/projects/*/<conv>.jsonl` (profile `work`): the transcripts, of which only the last 400 KiB is read.
- `$HOME/.config/claude-siesta/config.toml`.
- `$HOME/.claude/sessions/<pid>.json` and `$HOME/.claude-work/sessions/<pid>.json`: Claude Code's registry of live sessions (pid, conversation, name, name source, messaging socket), read by `resume --wait` and the hooks.
- agterm itself, through `/Applications/agterm.app/Contents/MacOS/agtermctl` (`window list`, `tree`, `session restore`, `session type`).

Written:

- `$HOME/.local/state/claude-siesta/<SESSION-ID>.json`: one state file per parked session (session, conv, profile, when it was parked, when claude last answered, the placeholder's pid). The placeholder deletes it on resume; the daemon deletes the files of sessions that are in no open agterm window, so a parked session in a closed window loses its file (Enter in its pane still resumes it, `claude-siesta resume` from another shell no longer finds it).
- `$HOME/.local/state/claude-siesta/<SESSION-ID>.resumed`: the unix time the placeholder last resumed the session, written right before the `exec`. Idle is never measured from before it. The daemon deletes it with the state files of sessions that are in no open agterm window.
- `$HOME/.local/state/claude-siesta/park.lock`: an empty file locked with `flock` from the recheck before the kill through the typed placeholder, and around the daemon's state-file cleanup, so a manual `park` and a daemon tick never park the same session twice or delete each other's state.
- `$HOME/.local/state/claude-siesta/claude-siesta.log`: one line per decision (time, action, session, conv, idle minutes, reason). The actions are `start`, `park`, `skip`, `park-failed`, `cleanup`, `tick-failed`, `retire` (the daemon's binary was replaced, launchd starts the new one), `wake` and `wake-failed` (`resume --wait` or `hook send` resumed a session; a failure carries one of the reasons `no-state`, `no-placeholder`, `placeholder-not-running`, `not-placeholder`, `signal-failed`, `exited` or `timeout`); `skip` is logged only for sessions running claude, with one of the reasons `not-claude`, `not-mapped`, `pid-not-claude`, `pane-closes`, `agent-working`, `flagged`, `selected` or `not-idle-enough`. It never contains transcript text or paths, and it is not rotated.
- `$HOME/Library/Logs/claude-siesta/claude-siesta.log` and `claude-siesta.err.log`: the daemon's stdout and stderr, written by launchd.
- `$HOME/Library/LaunchAgents/dev.pkarpovich.claude-siesta.plist`: the agent `claude-siesta install` writes.

## Dependency on the cc-map hooks

claude-siesta knows which conversation runs in which session only through cc-map, which Pavel's Claude Code hooks write: one entry per agterm session with `conv`, `profile`, `cwd`, `ts` and the claude `pid`. A session without an entry, or with an entry that has no pid, is never parked. On resume the SessionStart hook rewrites the entry's pid and re-pins the restore line, which is what makes a resumed session parkable again. Killing claude does not trigger the hook that removes an entry, so the entry survives parking by design.

## Install

```
brew install --cask pkarpovich/apps/claude-siesta
claude-siesta install
```

The cask installs a signed and notarized binary. `claude-siesta install` writes the launchd agent `dev.pkarpovich.claude-siesta` and loads it; run it once. The agent names the binary by the path it was started from (`/opt/homebrew/bin/claude-siesta`), not the versioned directory behind that link, and keeps the daemon alive only while that path exists. An upgrade needs nothing else: the daemon notices the file behind the path changed, logs `retire` and exits, and launchd starts the new version.

`claude-siesta uninstall` unloads the agent and removes its plist. The binary, the state files and the logs stay.

From a checkout, `mise run install` builds the release binary, copies it to `$HOME/.local/bin/claude-siesta` (through a temporary name and a rename, so placeholders already running keep their binary) and runs `claude-siesta install` from there; `mise run uninstall` unloads it. Whichever binary ran `install` is the one the agent starts. The directory holding it must be on the interactive fish PATH, because agterm types the pinned `claude-siesta` restore line into a login fish.

## Release

Pushing a tag `v<version>` that matches `Cargo.toml` runs `.github/workflows/release.yml`: `mise run check`, an arm64 build signed with the Developer ID and the hardened runtime, notarization (`notarytool` must answer `Accepted`; a bare binary cannot be stapled), a GitHub release with the zip and checksums, and the cask written into `pkarpovich/homebrew-apps`.

## Build

```
mise run check
```

Runs `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`, which includes `plutil -lint` over the generated agent. macOS only. CI runs the same on every pull request.
