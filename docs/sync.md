# Source sync

The tool syncs the sources as git snapshots (D-009).

## Requirements

1. The remote work tree holds exactly the files that git tracks or would add. A tracked file goes even when an ignore rule matches it; an untracked ignored file does not.
2. The sync never rewrites an unchanged file. Cargo decides a rebuild from file times.
3. Deletions and renames reach the remote host.
4. A sync without changes costs almost nothing.
5. Untracked ignored files, for example an untracked `.env`, never leave the local machine.

## Snapshot

The tool keeps its own git state in two places, so that all worktrees of a repository share the objects (D-019):

| State | Place | Shared by |
|---|---|---|
| Object folder | `<common git dir>/cargo-offload/v1/objects` | All worktrees of the repository |
| Index | `<git dir>/cargo-offload/v1/index` | One worktree |
| Indexes of the other sources | `<git dir>/cargo-offload/v1/sources/<key>/index` | One worktree |

`<common git dir>` is the folder that `git rev-parse --git-common-dir` prints. `<git dir>` is the folder that `git rev-parse --git-dir` prints.

For each snapshot, the tool runs git with these variables:

| Variable | Value |
|---|---|
| `GIT_INDEX_FILE` | `<git dir>/cargo-offload/v1/index` |
| `GIT_OBJECT_DIRECTORY` | `<common git dir>/cargo-offload/v1/objects` |
| `GIT_ALTERNATE_OBJECT_DIRECTORIES` | the object folder of the user repository, and those of the repositories of the other sources |

Then it runs `git ls-files`, `git add -A` without the Cargo target folders and the nested repositories, `git write-tree`, and `git commit-tree`. A nested repository and the path dependencies outside the repository are sources of their own, each with its own index, whose trees join the snapshot (see [Submodules](#submodules) and [Path dependencies outside the repository](#path-dependencies-outside-the-repository)).

For each source in a repository, `git ls-files -z -t -s --cached --ignored --exclude-standard` with the user's own index lists exactly the tracked files that an ignore rule matches. This command has no `GIT_INDEX_FILE` override and writes nothing. The snapshot force-adds the existing files from disk to the tool index on every call. Comparing that list with the same ignored-tracked list of the tool index removes a path that is no longer tracked and ignored; the ordinary `git add -A` then takes it if it is now untracked but not ignored. Deleted files leave through the same ordinary deletion path as every other tracked file. Nested repositories and outside repositories each use their own user's index in the same way. Cargo target folders and nested repository folders are still excluded after this reconciliation.

- Both ignored-tracked listings read only indexes and ignore rules. The index persists between calls, and git hashes only the files with changed file status, so the cost is close to `git status`; there is no full re-hash.
- New objects go to the folder of the tool. The refs, the index, and the object store of the user stay unchanged.
- The client runs only git commands that write no ref: `add`, `rm --cached`, `write-tree`, `commit-tree`, `pack-objects`, and read-only commands. `GIT_OBJECT_DIRECTORY` redirects objects only. A command such as `update-ref` or `commit` still writes into the refs of the user repository. The client keeps snapshot IDs in its own state file.
- The client sets the git variables for each child process only, never in its own environment.
- The snapshot reads the files on disk. Tracked files, including those that an ignore rule matches, their staged and unstaged changes, staged renames, unstaged deletions, and untracked files that git does not ignore are all part of it. The staging area of the user stays unchanged.
- The snapshot never holds a Cargo target folder, tracked or untracked, ignored or not, because the remote checkout would then replace the remote target folder with the local one. `git ls-files -t -s --cached --others --exclude-standard` lists the files, and the client leaves out (D-040):
  1. each folder whose `CACHEDIR.TAG` starts with the signature of the Cache Directory Tagging Specification. Cargo writes it into a target folder that Cargo itself creates, and the target sync writes it into every local target folder (see [Local target folder](target-sync.md#local-target-folder));
  2. each symbolic link to a folder with such a tag or with a profile folder (a folder one or two levels below it that holds `.cargo-lock`). mbx keeps `target` as a link to a folder that mbx creates, so Cargo writes no tag into it;
  3. the folder that the last target report named in the worktree, which the client records for each worktree in `target-folder/<worktree key>` of its state folder;
  4. the folder of `MBX_TARGET_DIR` when it lies in the worktree: mbx sets it for the workspace of the call, whose `target` link can still point to an empty folder.

  `git add` gets the folders with an untracked file as `:(top,exclude,literal)` pathspecs, so it never hashes them; an ignored folder needs none, and git refuses a pathspec that names an ignored path. When the tool index holds a file of one, `git rm -r --cached` removes it. An untracked folder without a tag and without a profile folder is a source folder and goes into the snapshot.
- The snapshot holds the bytes on disk: git applies no attribute and no line-ending setting. A clean filter (Git LFS, git-crypt), the conversion of `text` and `eol`, `ident`, and `working-tree-encoding` would otherwise change what the remote host builds, and the content would differ from the local file. The tool sets `GIT_ATTR_SOURCE` to the empty tree, so git reads no `.gitattributes` file of the work tree, `GIT_ATTR_NOSYSTEM=1`, `core.attributesFile=/dev/null`, and `core.autocrlf=false`. The empty tree follows the object format of the repository (`git rev-parse --show-object-format`). The remote checkout and its index refresh run with the same settings, so they write the bytes of the snapshot unchanged. `$GIT_DIR/info/attributes` of the user repository still applies: git reads it above all other attributes, and no setting turns it off. `GIT_ATTR_SOURCE` needs git 2.41 or later on both sides (release notes of 2.41.0: "git --attr-source=<tree> cmd"); an older git applies the attributes of the work tree.
- `GIT_ALTERNATE_OBJECT_DIRECTORIES` separates its entries with `:`. A path with `:` goes in C-style double quotes, which git removes.
- `git commit-tree` runs with `--no-gpg-sign`, the fixed author and committer `cargo-offload`, and the fixed time `@0 +0000`. The snapshot ID then depends only on the tree, and on the outside tree when the call has outside paths. An unchanged tree gives the same snapshot, and the identity of the user never reaches the remote host.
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

The remote host keeps one bare repository for each repository, `repos/v1/<repository key>/repo.git`. Each worktree has its own work tree, index, and ref. See [Remote layout](architecture.md#remote-layout).

The remote script indexes the pack into the shared `repo.git` and updates `refs/offload/<worktree key>`. Then it runs `git read-tree --reset -u <snapshot>` with `GIT_INDEX_FILE` set to the index of that worktree, `ws/<worktree key>/git/index`, and `GIT_WORK_TREE` set to its work tree. It writes the `.git` file of the work tree and sets the local file times that the call carries (see [Local file times on the remote host](target-sync.md#local-file-times-on-the-remote-host)). The outside tree goes into `ws/<worktree key>/outside/` in the same way (see [Path dependencies outside the repository](#path-dependencies-outside-the-repository)).

The shared `repo.git`, the git folder of each worktree, and the tool repository of a plain outside source use the object format of the local repository, SHA-1 or SHA-256 (D-057). `git init --bare` receives that format explicitly. For SHA-256, the worktree config has `repositoryformatversion = 1` and `[extensions] objectFormat = sha256`. SHA-256 needs git 2.29 or later on the remote host.

- `read-tree --reset -u` writes only the files with changed content. Unchanged files keep their file times and inodes, so Cargo does not rebuild them.
- It deletes the files that the snapshot removed and restores tracked files that changed on the remote host. Untracked files, for example `target/`, stay.
- It touches no shared ref. `git reset --hard` is rejected: it updates `HEAD` and `ORIG_HEAD` of the shared repository, so parallel worktrees fail.
- Syncs apply in parallel. `index-pack` and `update-ref` on separate refs are safe in parallel, so each sync takes the repository lock only shared, from before its guard to the end of the apply; only the prune of `cargo offload gc` takes it exclusive (see [Shared and exclusive locks](transport.md#shared-and-exclusive-locks)).
- The script creates `repo.git` when it is absent. Two parallel `git init` calls on one folder fail: 195 of 200 parallel pairs failed locally on 2026-11-27, with `cannot mkdir`, `cannot copy`, or `could not lock config file`. Each call therefore initialises its own folder and renames it into place, and the first rename wins. 300 rounds of 3 parallel calls gave 0 failures and no leftover folder.
- Each sync adds one pack file. The remote script runs `git gc --auto` in `repo.git` after the apply, with the built-in thresholds of git: a repack above 50 pack files, and removal of unreachable objects after 2 weeks (D-024). The 2 weeks keep a pack safe until its ref update in a parallel sync. `cargo offload gc` prunes with `--prune=now` under the exclusive lock (see [Housekeeping](architecture.md#housekeeping)).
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
- The record is the file `<common git dir>/cargo-offload/v1/confirmed/<host>.snapshots`, with the header `cargo-offload confirmed snapshots 1`, then one line `<worktree key> <snapshot>` for each worktree. Another version or a record that does not parse counts as no confirmations and is replaced (D-055). The client changes it under the lock file `<host>.lock`, writes a temporary file, and renames it over the record. Two worktrees that confirm at the same time therefore both keep their line.
- In the file name, the host keeps ASCII letters, digits, `-`, `_`, `@`, and `.`. Every other byte, and a leading `.`, become `%` and two hex digits.

### Objects removed by `git gc` of the user

The tool index can name a blob that only the object folder of the user holds, for example a change that the user staged and then unstaged. No ref of the user reaches that blob, so `git gc` of the user can remove it. The next snapshot or pack then fails.

- After exit code 128 from `write-tree` of any source, from the helper `commit-tree`, or from `pack-objects`, the client looks for missing objects. It reads no message of git: `git write-tree --missing-ok` writes the tree of the failed index without a check, and `git rev-list --objects --missing=print` prints each missing object of that tree, or of the snapshot and the assumed snapshots after a failed pack, with a leading `?`.
- When an object is missing, the client deletes the tool index and the indexes of the other sources, and forgets all confirmed snapshots of the host. It then takes one full snapshot, which hashes every file again, and sends a full pack. A second failure is an error.

Checked on 2026-11-27 with git 2.54.0, after `git add`, `git reset`, and `git gc --prune=now` in the user repository:

- Without an edit, `write-tree` reused the cached tree of the index and succeeded.
- After an edit in the folder of the lost blob, `write-tree` printed `invalid object` and exited with 128.
- A full pack printed `unable to read <blob>` and exited with 128.
- `rev-list --objects --missing=print` exited with 0 and printed `?<blob>`. It also printed a missing commit as `?<commit>`.

## Submodules

`git add` stores a nested repository as a gitlink, a commit pointer, and the remote checkout would leave its folder empty. The snapshot therefore takes the files of each nested repository as regular entries of the tree:

- A nested repository is a folder that is the top of a work tree of its own: an initialized submodule, or another repository inside the worktree. `git ls-files --others` lists it as `<folder>/`, or the tool index holds it as a gitlink from a snapshot before; `git rev-parse --show-toplevel` in the folder names the folder itself.
- `git add` of the parent leaves it out with an excluding pathspec, and `git rm --cached` removes a gitlink of it from the tool index. git therefore never needs a commit of it, so a nested repository without a commit works as well.
- The nested repository is a source of its own: git hashes its files on disk with its own index, `<git dir>/cargo-offload/v1/sources/<key>/index`, its ignore rules, its target folders, and its uncommitted and untracked files, as for the worktree. Its own user index also decides which tracked files an ignore rule matches. The key hashes its absolute path. Its own nested repositories follow in the same way, so submodules of submodules work.
- The client joins the tree of each source into the tree of its parent with an index of its own (`<git dir>/cargo-offload/v1/join-index`): `git read-tree <parent tree>`, then `git read-tree --prefix=<folder>/ <tree>` for each nested repository, then `git write-tree`. A repository without a nested repository needs no join.
- The object folder of each nested repository is an alternate of every git call of the snapshot and of the pack, so a blob that it holds is never copied into the tool objects.
- The times of its files carry their path below the worktree (D-043).
- The snapshot removes the index of a source that it did not use, so a source that comes back gets the times of all its files.
- A submodule without a checkout has an empty folder locally, which git does not list, so the snapshot holds nothing of it. The remote work tree has no folder there, and Cargo sees no package in either place.
- Build scripts that call git in the remote work tree see the files of a submodule as files of the snapshot, not as a submodule.

## Path dependencies outside the repository

A path dependency can lie outside the worktree, for example a sibling crate `../lib`. The client finds these packages with the local `cargo metadata --no-deps --format-version 1` in the folder of the call, with the arguments of the command that move the workspace (`--manifest-path`, `--config`, `-Z`; see [Target folder](target-sync.md#target-folder)):

- The members of the workspace are needed, and so is each path dependency of a needed package. For each needed path dependency that no output listed, the client asks `cargo metadata --no-deps --manifest-path <folder>/Cargo.toml` with the same `--config` and `-Z` arguments, so the path dependencies of path dependencies count too. `OutsidePaths` in `offload-core` holds the decision.
- `--no-deps` resolves no registry and writes no `Cargo.lock`, so the questions need neither the network nor a local crate folder. Each folder is asked at most once. One question took 16 ms locally ([The mbx check lane](target-sync.md#the-mbx-check-lane)).
- Each needed package outside the worktree is an outside path. A package that inherits values from its workspace needs the root manifest, so the `Cargo.toml` of a workspace root outside the worktree is an outside path too, but not the other members of that workspace. A path inside another outside package folder adds nothing, and a folder that holds the worktree cannot go to the remote host beside it: such an outside path is left out, and remote Cargo fails on it. An outside path whose folder is the local home folder or contains it stops the call with an error naming that path, because its snapshot would otherwise take the whole home.
- A failed `cargo metadata` stops the call with its error: local Cargo cannot build the workspace either, so the call could not continue locally.
- `[patch]` entries with a `path` do not appear in `cargo metadata --no-deps`, so the client reads them itself, with the TOML parser `toml` 0.9 (already in `Cargo.lock`): from the workspace root manifest, relative to its folder; from each `.cargo/config.toml` and old `.cargo/config` from the folder of the call up to `/`, and from `config.toml` and `config` in the local `CARGO_HOME`, each relative to the folder that holds its `.cargo` or `CARGO_HOME` folder, as Cargo resolves paths of its configuration; and from each `--config` argument, a file relative to the folder that holds its folder, else a TOML value relative to the folder of the call. Cargo loads each patched package, used or not, so each patched folder is needed, with its own path dependencies. A file that does not exist adds nothing.

Known limit: `include =` in a Cargo configuration file is not followed. A `[patch]` path that appears only in an included file is therefore not found as an outside path.

The outside paths go into the snapshot as sources of their own, so they take part in the file times of D-043 and in the rules for target folders:

- The outside paths in one repository form one source: the root of the repository, its own user index (including tracked files that an ignore rule matches), its ignore rules, and the outside paths as pathspecs, with an index for each repository and set of paths. Its nested repositories join as for the worktree.
- The outside paths in no repository form one source for each folder that holds them, with an empty bare repository of the tool in `sources/<key>/git` as `GIT_DIR` and the folder as `GIT_WORK_TREE`. Only the ignore files in the folder and the global ignore file of the user apply.
- The client joins the trees of these sources into the outside tree, each one at its absolute path without the leading `/`, and writes a commit of it, with the fixed identity and time of the snapshot. The snapshot commit names that commit as its only parent. One snapshot ID therefore still names all content: the confirmed state, `stale tree`, and the pack stay as they are, and a pack of the snapshot carries the outside tree. The helper commit also gets the parents of the assumed snapshots as parents, so a changed outside file goes as a delta.
- On the remote host, `ws/<worktree key>/outside/` gets the outside tree with its own index, `ws/<worktree key>/git/outside-index`, in the same way as the work tree, with the times of its files. A snapshot without outside paths removes both.
- In the mount namespace, each folder that holds outside paths appears at its local path, so the relative layout and the absolute paths are the same as locally (see [Same paths](target-sync.md#same-paths)). The direct method and no method keep the work tree at its remote path, so a relative path out of it leads into the workspace folder, not to the outside paths. There, the client prints one line on each call that names the folders, and remote Cargo fails on them.
- Build scripts that call git see the outside tree as the parent of `HEAD`.

## Object growth

The commits have no parent, besides the commit of the outside tree that a snapshot with outside paths names, which has none itself. After a prune, the local object folder and `repo.git` keep only the objects of the last confirmed snapshot of each worktree. Pruning holds the repository lock, so it never runs during a sync.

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
