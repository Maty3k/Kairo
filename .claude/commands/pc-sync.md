---
description: Send the working tree to the dev PC, then build and deploy it (tools/mac/pc sync, build, deploy), between the owner's play sessions.
argument-hint: "[--allow-large] [--force]"
---
Ship the current working tree to the PC and, when asked, build and deploy it:

1. Run `tools/mac/pc status` and continue only on IDLE (exit 0). Otherwise work on the Mac. `--force` needs the owner's OK in this conversation.
2. Run `tools/mac/pc sync $ARGUMENTS`. It snapshots the index, your changes and the untracked files that are not ignored, and sends them to `C:\kairo\src` on the PC, branch `snapshot`.
   - It pushes with git to a ref that is never checked out, then checks that commit out in `C:\kairo\src`, discarding any changes made there.
   - Your branches, index and stash stay as they are. The snapshot goes to the PC only, never to GitHub.
   - Ignored folders (`.dogfood/`, `.private/`, `target/`) never leave the Mac.
   - Untracked files over 50 MiB are refused: add them to `.gitignore`, or pass `--allow-large`.
3. Run `tools/mac/pc build`, or `tools/mac/pc build -p <package>` for one package. It runs `cargo build --release --locked` as a hidden `\Kairo\Run` job in the owner's session, at below-normal priority and never as an administrator, into `C:\kairo\build\target`. It stops by itself if the owner becomes active (exit 3); one that `kairo-devrun` stopped for another reason, which it names (its 1-hour limit, a game, a fullscreen window), exits 1. It refuses while `Cargo.lock` is not in the snapshot (builds use only a committed one): after a dependency change, commit the updated `Cargo.lock` first. First builds take minutes, so give the Bash call a long timeout. A new or wiped PC has no `kairo-devrun` yet: there, once and with the owner's OK, `tools/mac/pc build --first --force` builds it alone and `tools/mac/pc deploy --force` puts it in place; then build and deploy as usual. On failure it prints the end of the log; `tools/mac/pc logs build-<utc>` shows more.
4. Run `tools/mac/pc deploy`. It refuses a build without `kairo-devrun.exe` (after `-p`, build it too). It copies Kairo's programs to `C:\kairo\bin\<build-id>`, points `C:\kairo\bin\current` at it, restarts the watch agent and keeps 3 builds. `tools/mac/pc rollback` returns to the previous build.
5. After changing the PC scripts in `tools/pc/`, run `tools/mac/pc doctor`. Before syncing, `tools/mac/pc doctor --local` runs the Mac's copy instead.

Never deploy while a job runs or the owner plays. Report the snapshot id, the build result and the build id in one or two sentences. Ask the owner a plain question when the problem is the PC itself rather than the code.
