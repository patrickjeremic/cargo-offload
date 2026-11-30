# Source sync

The tool syncs the sources as git snapshots (D-009).

## Requirements

1. The remote work tree holds exactly the files that git tracks or would add. It holds no ignored file.
2. The sync never rewrites an unchanged file. Cargo decides a rebuild from file times.
3. Deletions and renames reach the remote host.
4. A sync without changes costs almost nothing.
5. Ignored files, for example `.env`, never leave the local machine.

## Snapshot

The tool keeps its own git state in two places, so that all worktrees of a repository share the objects (D-019):

| State | Place | Shared by |
|---|---|---|
| Object folder | `<common git dir>/cargo-offload/objects` | All worktrees of the repository |
| Index | `<git dir>/cargo-offload/index` | One worktree |

`<common git dir>` is the folder that `git rev-parse --git-common-dir` prints. `<git dir>` is the folder that `git rev-parse --git-dir` prints.

For each snapshot, the tool runs git with these variables:

| Variable | Value |
|---|---|
| `GIT_INDEX_FILE` | `<git dir>/cargo-offload/index` |
| `GIT_OBJECT_DIRECTORY` | `<common git dir>/cargo-offload/objects` |
| `GIT_ALTERNATE_OBJECT_DIRECTORIES` | the object folder of the user repository |

Then it runs `git ls-files`, `git add -A` without the Cargo target folders, `git write-tree`, and `git commit-tree`.

- The index persists between calls. git hashes only the files with changed file status, so the cost is close to `git status`.
- New objects go to the folder of the tool. The refs, the index, and the object store of the user stay unchanged.
- The client runs only git commands that write no ref: `add`, `rm --cached`, `write-tree`, `commit-tree`, `pack-objects`, and read-only commands. `GIT_OBJECT_DIRECTORY` redirects objects only. A command such as `update-ref` or `commit` still writes into the refs of the user repository. The client keeps snapshot IDs in its own state file.
- The client sets the git variables for each child process only, never in its own environment.
- The snapshot reads the files on disk. Staged and unstaged changes, staged renames, unstaged deletions, and untracked files that git does not ignore are all part of it. The staging area of the user stays unchanged.
- The snapshot never holds a Cargo target folder, ignored or not, because the remote checkout would then replace the remote target folder with the local one. `git ls-files -t -s --cached --others --exclude-standard` lists the files, and the client leaves out (D-040):
  1. each folder whose `CACHEDIR.TAG` starts with the signature of the Cache Directory Tagging Specification. Cargo writes it into a target folder that Cargo itself creates, and the target sync writes it into every local target folder (see [Local target folder](target-sync.md#local-target-folder));
  2. each symbolic link to a folder with such a tag or with a profile folder (a folder one or two levels below it that holds `.cargo-lock`). mbx keeps `target` as a link to a folder that mbx creates, so Cargo writes no tag into it;
  3. the folder that the last target report named in the worktree, which the client records for each worktree in `target-folder/<worktree key>` of its state folder;
  4. the folder of `MBX_TARGET_DIR` when it lies in the worktree: mbx sets it for the workspace of the call, whose `target` link can still point to an empty folder.

  `git add` gets the folders with an untracked file as `:(top,exclude,literal)` pathspecs, so it never hashes them; an ignored folder needs none, and git refuses a pathspec that names an ignored path. When the tool index holds a file of one, `git rm -r --cached` removes it. An untracked folder without a tag and without a profile folder is a source folder and goes into the snapshot.
- The snapshot turns the Git LFS filter off, so the remote host receives the file content and not the LFS pointers.
- `GIT_ALTERNATE_OBJECT_DIRECTORIES` separates its entries with `:`. A path with `:` goes in C-style double quotes, which git removes.
- `git commit-tree` runs with `--no-gpg-sign`, the fixed author and committer `cargo-offload`, and the fixed time `@0 +0000`. The snapshot ID then depends only on the tree. An unchanged tree gives the same snapshot, and the identity of the user never reaches the remote host.
- The snapshot carries the local file times, in nanoseconds, so the remote work tree has the same times as the local one (D-043). It takes the time of each regular file that is new since the last snapshot (untracked in the tool index) or whose file status differs from the tool index (`git diff-files --name-only`, which reads no content), or of every listed file when the remote host needs all times. The client reads each time with `lstat` before `git add` reads the content, so a file that changes in between reaches the remote host with its new content and an older time; the local file is then newer, and local Cargo builds again instead of taking the old build as fresh. The times reach the remote host in the script of the call; the remote script sets them after the checkout. See [Local file times on the remote host](target-sync.md#local-file-times-on-the-remote-host).

Prototype on this repository (2026-11-27): the first snapshot took 8 to 11 ms. The user object store kept 26 files before and after, and `git status` stayed clean.

## Transfer

- The tool sends a delta pack of the objects that the remote host does not have. The pack excludes every snapshot that the remote host confirmed for any worktree of the repository (D-019).
- The client writes a helper commit `git commit-tree <new tree> -p <confirmed 1> -p <confirmed 2> ...` in its own object folder, with one parent for each confirmed snapshot. It then runs `git pack-objects --revs --thin --stdout` with the input lines `<new>`, `<helper>`, and `^<confirmed>` for each confirmed snapshot.
- The parent edges let git send changed files as deltas against the remote objects. No ref points to the helper commit, so a prune removes it.
- The first sync of a new worktree therefore sends only the changes against the other worktrees, also when they are on other branches.
- Without any confirmed snapshot of the repository, the tool sends a full pack.
- When the new snapshot is itself a confirmed snapshot, the call sends no pack. The remote script only checks that `repo.git` has it, then applies it.
- The pack goes on the standard input of the Cargo call. See [Round trips](transport.md#round-trips).

Measured on 2026-11-27, first sync of a second worktree, pack bytes:

| Repository and difference to worktree 1 | Full pack | `^<confirmed>^{tree}` | Helper commit |
|---|---|---|---|
| This repository, 3 files edited | 17,502 | 6,097 | 578 |
| ripgrep, 3 files edited | 692,123 | 11,217 | 674 |
| ripgrep, tree of `HEAD~20` | 675,667 | 244,973 | 8,312 |
| tokio, 3 files edited | 1,568,422 | 7,576 | 548 |
| tokio, tree of `HEAD~200` | 1,468,555 | 1,019,960 | 127,351 |

Both reduced packs applied correctly into the shared bare repository on `hetzner`, in 104 to 112 ms.

## Apply on the remote host

The remote host keeps one bare repository for each repository, `repos/<repository key>/repo.git`. Each worktree has its own work tree, index, and ref. See [Remote layout](architecture.md#remote-layout).

The remote script indexes the pack into the shared `repo.git` and updates `refs/offload/<worktree key>`. Then it runs `git read-tree --reset -u <snapshot>` with `GIT_INDEX_FILE` set to the index of that worktree, `ws/<worktree key>/git/index`, and `GIT_WORK_TREE` set to its work tree. It writes the `.git` file of the work tree and sets the local file times that the call carries (see [Local file times on the remote host](target-sync.md#local-file-times-on-the-remote-host)).

- `read-tree --reset -u` writes only the files with changed content. Unchanged files keep their file times and inodes, so Cargo does not rebuild them.
- It deletes the files that the snapshot removed and restores tracked files that changed on the remote host. Untracked files, for example `target/`, stay.
- It touches no shared ref. `git reset --hard` is rejected: it updates `HEAD` and `ORIG_HEAD` of the shared repository, so parallel worktrees fail.
- Applying needs no repository lock. `index-pack` and `update-ref` on separate refs are safe in parallel.
- The script creates `repo.git` when it is absent. Two parallel `git init` calls on one folder fail: 195 of 200 parallel pairs failed locally on 2026-11-27, with `cannot mkdir`, `cannot copy`, or `could not lock config file`. Each call therefore initialises its own folder and renames it into place, and the first rename wins. 300 rounds of 3 parallel calls gave 0 failures and no leftover folder.
- Each sync adds one pack file. The remote script runs `git gc --auto` in `repo.git` after the apply, with the built-in thresholds of git: a repack above 50 pack files, and removal of unreachable objects after 2 weeks (D-024). The 2 weeks keep a pack safe until its ref update in a parallel sync.
- git hashes the content, so an edit that keeps the size and the file time still syncs.

Measured on `hetzner` on 2026-11-27, two worktrees applying at the same time, 20 rounds each:

| Update step | Failed rounds |
|---|---|
| `git reset --hard` in a shared bare repository | 10 of 20 and 12 of 20: `cannot lock ref 'HEAD'` or `'ORIG_HEAD'` |
| `git read-tree --reset -u` with an index for each worktree | 0 of 20 |
| One `git worktree` for each workspace | 0 of 20 |

## Confirmed state

The client records, for each host and repository, the last snapshot that the remote host confirmed for each worktree. The number of exclusion lines of a pack is therefore at most the number of worktrees.

- Each call names the snapshots that it assumes. The remote script checks that `repo.git` has each of them.
- When it does not, the script answers `stale tree`. The client then forgets all confirmed snapshots of that host, sends a full pack, and repeats the call once. Without the forget step, every later call would assume the missing snapshot again.
- A full pack has no prerequisite. A second `stale tree` is therefore an error and not a retry. This bound follows from the protocol, not from a tunable limit.
- The record is the file `<common git dir>/cargo-offload/confirmed/<host>.snapshots`, with one line `<worktree key> <snapshot>` for each worktree. The client changes it under the lock file `<host>.lock`, writes a temporary file, and renames it over the record. Two worktrees that confirm at the same time therefore both keep their line.
- In the file name, the host keeps ASCII letters, digits, `-`, `_`, `@`, and `.`. Every other byte, and a leading `.`, become `%` and two hex digits.

### Objects removed by `git gc` of the user

The tool index can name a blob that only the object folder of the user holds, for example a change that the user staged and then unstaged. No ref of the user reaches that blob, so `git gc` of the user can remove it. The next snapshot or pack then fails.

- After exit code 128 from `write-tree`, from the helper `commit-tree`, or from `pack-objects`, the client looks for missing objects. It reads no message of git: `git write-tree --missing-ok` writes the tree of the index without a check, and `git rev-list --objects --missing=print <tree> <assumed snapshots>` prints each missing object with a leading `?`.
- When an object is missing, the client deletes the tool index and forgets all confirmed snapshots of the host. It then takes one full snapshot, which hashes every file again, and sends a full pack. A second failure is an error.

Checked on 2026-11-27 with git 2.54.0, after `git add`, `git reset`, and `git gc --prune=now` in the user repository:

- Without an edit, `write-tree` reused the cached tree of the index and succeeded.
- After an edit in the folder of the lost blob, `write-tree` printed `invalid object` and exited with 128.
- A full pack printed `unable to read <blob>` and exited with 128.
- `rev-list --objects --missing=print` exited with 0 and printed `?<blob>`. It also printed a missing commit as `?<commit>`.

## Inputs outside the snapshot

- Submodules: `git add` stores only a commit pointer. The tool snapshots each submodule and joins the trees.
- Path dependencies outside the repository: the tool finds them with `cargo metadata`. It syncs them with the same relative layout.

## Object growth

The commits have no parent. After a prune, the local object folder and `repo.git` keep only the objects of the last confirmed snapshot of each worktree. Pruning holds the repository lock, so it never runs during a sync.

A pack against a commit without a shared history must exclude the tree of that commit, not only the commit:

- `^<confirmed>` alone excludes nothing. git marks the trees of an excluded commit as known only when that commit is a parent of a sent commit. The pack then holds the full tree.
- `^<confirmed>^{tree}` marks all objects of the confirmed tree as known. The pack then holds only the new commit, the changed trees, and the changed blobs.
- The changed blobs go as whole objects and not as deltas. git uses delta bases from the remote side only along a parent edge, so `--thin` has no effect here.

Measured on 2026-11-27, with a scratch copy of this repository (13 files). `c1` and `c2` have no parent. `c2` is the tree of `c1` with one change:

| Change in `c2` | Full pack of `c2` | `c2 ^c1`, `--thin` | `c2 ^c1^{tree}` | Same change with `c1` as parent, `--thin` |
|---|---|---|---|---|
| One line added to `src/main.rs` (7,687 bytes) | 17,489 bytes | 17,489 bytes | 2,688 bytes, 4 objects | 336 bytes |
| One byte changed in `Cargo.lock` (12,516 bytes) | | 17,482 bytes | 3,677 bytes | 271 bytes |
| One new file `src/new.rs` | | 17,531 bytes | 657 bytes | |

Remote apply on `hetzner` (git 2.56.1), 2026-11-27:

- A bare `repo.git` with only `c1` received the 2,688-byte pack through `git index-pack --stdin --fix-thin`. `git fsck --no-dangling` reported no problem, and `git reset --hard` wrote the change.

A delta pack is possible without a parent chain. The client writes a temporary helper commit `git commit-tree <new tree> -p <confirmed>` in its own object folder. It then packs `<new>`, `<helper>`, and `^<confirmed>` with `--thin`.

- For the `src/main.rs` change, this pack was 399 bytes, with 3 deltas against objects of `c1`.
- On `hetzner`, `git index-pack --stdin --fix-thin` completed the pack, and `git fsck --no-dangling` reported no problem. No ref points to the helper commit, so a prune removes it.
- The design selects the helper commit, with one parent for each confirmed snapshot. See [Transfer](#transfer).
