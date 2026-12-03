# windows-bar-rs: notes for Claude

A Windows 11 dock and taskbar in Rust (see [README.md](README.md), [PORTING.md](PORTING.md)).
The interface is in Polish.

## Sessions: one orchestrator, workers under it

The user writes features and changes into one main session. That session is the **orchestrator**.
A session started by another session with a brief is a **worker**.

### Orchestrator (the main session)

- Do small things in this session: questions, reading code, a one-file fix, anything a few tool
  calls settle.
- Give a feature, or any change spanning several files, its own worker session:
  `start_session` with `use_worktree: true` and `context: "fresh"`. The brief must stand alone:
  the goal, the files or modules it may touch, what done looks like, how to check it, and
  "commit on your branch; don't push, merge or deploy".
- Two running workers never touch the same files. If two features overlap, start the second
  once the first is merged.
- Run at most three workers at a time. Each one is a full session and uses as much as this one.
- Keep this session's context lean: send wide code searches to an Explore subagent and don't
  read large files here unless the decision needs them.
- A worker's report is a claim, not proof. Read its branch's diff
  (`git diff master...refs/heads/<branch>`) and confirm it builds before telling the user it is
  done, in a few lines.
- Merge a worker's branch into `master` only when the user says so. Push only when asked.
- A finished worker must not stay in the sidebar. As soon as its branch is merged into `master`
  (or the user drops its work), archive its session with `archive_session`. The app may leave
  its worktree folder behind (detached, with a few GB in `target\`). If
  `git -C <worktree> status --short` is empty, remove it with `git worktree remove --force <path>`.
  Its branch stays in git.
- Deploy to the live dock (below) only from this session, on `master`, after the merge.

### Worker (a session started with a brief)

- Do the brief and nothing else. Touch only the files it names; if you need others, stop and
  say so in your report instead.
- Use subagents (Explore, Plan, a reviewer) for searching and checking. Don't start sessions.
- Commit on your own branch. Don't push, merge, deploy, or touch `dist\` or the running dock.
- Don't archive yourself: the orchestrator archives you once your branch is merged.
- Before reporting, make sure `cargo build` passes; for UI changes, also check with the
  offscreen capture below. Report what changed, your branch, and what you did not verify.
- Each worktree has its own `target\`, so the first build there compiles everything.

## Building

- `cargo` and `rustfmt` are not on PATH in Claude's shells. Prepend them first:
  PowerShell `$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"`,
  Bash `export PATH="$HOME/.cargo/bin:$PATH"`.
- `cargo build --release` takes about 10 minutes: run it in the background.
- The repo mixes LF and CRLF files and is not fully rustfmt-clean. Format only the files you
  changed (`rustfmt <file>`), never the whole repo.

## Checking without touching the live dock

- `windows-bar-rs.exe --dock-capture out.png [edit]` renders the dock offscreen to a PNG. Point
  `APPDATA` at a scratch folder holding a copy of `windows-bar-rs\config.json`; otherwise the
  capture reads the live config.
- Don't run a second full dock (`WINDOWSBAR_RS_INSTANCE=x`) while the user's dock runs: when it
  exits it restores the Windows taskbar under the real dock.

## Deploying the live dock (orchestrator only)

- The live dock is two processes, the dock and its `--restore-taskbar <pid>` watchdog, usually
  from `dist\windows-bar-rs.exe`. Check first where it runs:
  `Get-CimInstance Win32_Process -Filter "Name='windows-bar-rs.exe'" | Select ProcessId, ExecutablePath, CommandLine`.
  If it runs from `target\release`, rename that exe before building (a running exe can be
  renamed), or the build fails with "access denied".
- **Never start the dock with `Start-Process` (or any launch) from the Bash or PowerShell tool.**
  The Claude desktop app is an MSIX package, so a process started there gets virtualized AppData
  and reads and writes a private copy of `%APPDATA%\windows-bar-rs`; the user then sees their
  layout "reset". The tool shells may see that private copy too. Start the dock with
  `schtasks /run /tn "WindowsBar-rs ($env:USERNAME)"` (the autostart logon task) or in the
  user's Terminal panel.
- Swap by renaming, not by copying over a stopped exe (the watchdog keeps it mapped briefly):
  1. Build `--release`, and compare it with `dist` so a deploy never goes backwards.
  2. Copy `dist\windows-bar-rs.exe` to `dist\windows-bar-rs.prev.exe`.
  3. `Rename-Item dist\windows-bar-rs.exe windows-bar-rs.old.exe` while it runs.
  4. Copy `target\release\windows-bar-rs.exe` into `dist`.
  5. Stop the dock's main process (not the watchdog), then `Wait-Process` on both.
  6. `schtasks /run /tn "WindowsBar-rs ($env:USERNAME)"`.
  7. Check with `Get-FileHash` that `dist` matches `target\release`, then delete `.old.exe`.

## Commits

- Before any commit, `git config user.email` must be `Sp3EdQQ@users.noreply.github.com`.
  Never set or commit with any other address.
- Commit and push only when the user asks. `origin` is the public repo
  Sp3EdQQ/YourFutureWindowsBar, default branch `master`.
