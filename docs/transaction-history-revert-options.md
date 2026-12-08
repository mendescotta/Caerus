# System transaction history and revert — options

Status: **research / options, not approved.** Written for later review; no
decisions have been made beyond the scope below.

## Intent

Add two capabilities to Caerus, inspired by
[xbps-transaction-log](https://github.com/MordechaiShebuel/xbps-transaction-log):

1. **Syslog import** — show every xbps transaction on the machine, including
   ones run from a terminal, not only those Caerus ran itself.
2. **Revert** — for a past transaction, build the inverse set of changes and
   send it through Caerus's normal preview → apply flow (no copy-paste shell
   commands).

Motivation: general feature growth. History and revert are weighed equally.

Not pulling in the upstream project: it is ~150 lines of Common Lisp needing
SBCL + Quicklisp at runtime, its version regex misses alphanumeric versions,
it drops time-of-day, its revert output uses a `pkg@version` syntax xbps does
not accept, and it ignores rotated logs and the package cache. The idea is
reimplemented in Rust.

### Non-goals (for a first version)

- APK revert (see *Platform scope*).
- Reverting non-package actions (repo add/remove, alternatives, hold flags).
- Fetching old package versions from the network or archive mirrors.

### Anti-goals

- A revert that silently does something other than what the preview showed.
- A revert that leaves the system with broken shlib dependencies without
  the preview making that visible.
- History disappearing for users without socklog (the Void default install).

## Prior art (from the user's GitHub stars, 2026-12-01)

Of 219 starred repos, only `xbps-transaction-log` is a dedicated xbps
history tool. Others checked:

- **[leahneukirchen/xtools](https://github.com/leahneukirchen/xtools)
  `xdowngrade`** installs `.xbps` files by symlinking them into a `mktemp`
  dir, running `xbps-rindex -a`, checking every package registered
  (`xbps-query -i --repository=$T -L`), then `xbps-install -i -R $T -f`
  (`-i` = ignore configured repos). It is a working reference for D1
  below and confirms the approach. Good details to copy: the registration
  count check and `-i`.
- **xtools `xilog`** lists installed packages by `install-date` from the
  pkgdb (`xbps-query -p install-date -s ''`). This history source **does not
  need socklog**. It only shows the *current* version and when it was last
  installed or updated, with no old versions and no removals. Still, it
  covers terminal-run changes as a fallback (see Decision 1). (`xlog` is
  about void-packages git history and isn't relevant.)
- **octoxbps, iruka-xbps, nebula-gtk, void-linux-discover, vup/vuru:** none
  read socklog or offer revert. Their "transaction" files are about running
  transactions; octoxbps only shows `install-date` in package info.

## Findings (verified on a Void system, 2026-12-01)

**Log location and access.** `/var/log/socklog/xbps/` contains `current`
plus rotated `@<tai64n>.s` (processed) and `@<tai64n>.u` (unprocessed) files.
All are plain ASCII text, mode 644 — readable without the helper. svlogd
defaults keep ~10 files of ~1 MB, which here covered about 2.5 months.
xbps logs to syslog by default (`syslog=true` in
`/usr/share/xbps.d/xbps.conf`); the logs only exist if the `socklog-unix`
service is enabled.

**Line formats.** `socklog-unix/log/run` uses `svlogd -ttt`, prefixing a
**UTC** timestamp `YYYY-MM-DDTHH:MM:SS.xxxxx`. Newer lines also carry the
syslog **local** date after the facility; older lines lack it:

```
2026-11-28T13:00:51.05864 user.notice: Nov 28 15:00:51 xbps-install: pcaudiolib-1.2_2: updating to 1.3_1 ... (rootdir: /)
2026-10-05T16:26:34.68238 user.notice: xbps-install: Installed `foo-1.0_1' successfully (rootdir: /).
```

Use the svlogd UTC stamp (always present, sortable) and convert to local
time for display. Message kinds seen, by frequency:

| Message | Meaning |
|---|---|
| ``xbps-install: Updated `PKGVER' successfully`` | upgrade or downgrade completed (new pkgver) |
| `xbps-install: PKGVER: updating to VER ...` | upgrade started; carries old pkgver + new version |
| ``xbps-install: Installed `PKGVER' successfully`` | fresh install |
| ``xbps-remove: Removed `PKGVER' successfully`` | removal |
| `xbps-install: [reposync] failed to fetch ...`, `the RSA signature is not valid!`, `removed pkg archive...` | errors/noise; may mark a group as failed |

Names and versions must be split with xbps rules (last `-` before a
version-with-revision `_N`), not a digits-only regex — versions like
`1.4rc5_3` exist in the cache.

**No transaction boundaries.** Lines have no PID or run id. A "transaction"
must be inferred by grouping lines close in time.

**Package cache.** `/var/cache/xbps` held ~2,100 `.xbps` (+ `.sig2`) files
here, so many old versions are available. It has **no repodata index**, so
`xbps-install -R /var/cache/xbps` cannot install from it directly.
`xbps-install -f` with a pkgver performs a downgrade when that version is in
a configured repository (per `xbps-install(1)`).

**Caerus today.** `caerus/src/backend/history.rs` records only Caerus-run
transactions to `$XDG_DATA_HOME/caerus/history.log` (v2 TSV): command line,
status, free-text previewed changes (e.g. `foo · Completed`,
`1.0_1 → 2.0_1`) and log output. No structured per-package before/after.
`caerus-helper` exposes a fixed verb → argv table (`INSTALL`, `REMOVE`,
`REINSTALL` = `xbps-install -f`, `HOLD`, `REPOLOCK`, …); nothing accepts an
extra repository path.

**Own cache cleanup works against revert.** Caerus's "Clean cache" runs
`xbps-remove -O`, which deletes obsolete (i.e. old) package versions — exactly
what revert needs.

**APK.** apk-tools v3 logs write transactions to `/var/log/apk.log`
([apk(8)](https://man.archlinux.org/man/apk)); Alpine 3.23 ships apk-tools v3
([Alpine wiki](https://wiki.alpinelinux.org/wiki/Apk)). Record format not
researched.

## Decision 1 — how the two histories relate

**A. One merged timeline (recommended).** Syslog is the source of truth for
xbps package changes. A syslog group that matches a Caerus record (overlapping
package set, timestamps within a few seconds) shows as one entry tagged
"via Caerus" carrying Caerus's log output. Terminal transactions appear as
plain entries. Non-package Caerus actions (sync, cache clean) stay in the list
as today. Without socklog, falls back to today's Caerus-only view plus a
one-line hint about enabling it.
*Trade-off:* matching is heuristic; rarely a pair fails to match (shown twice)
or two close runs merge.

**B. Two tabs: "Caerus" and "System".** No matching logic; revert only on the
System tab (only syslog has structured versions).
*Trade-off:* never wrong, but duplicates and the user must know where to look.

**C. Syslog only.** Retire Caerus's package records; keep its log for
non-package actions only.
*Trade-off:* cleanest model, but users without socklog lose history entirely.

**Complement to any option:** have Caerus record structured per-package
changes itself (a `v3` history record with name, old pkgver, new pkgver,
action). Then Caerus-run transactions are revertible even without socklog,
and matching in A gets better, but it stays heuristic: Caerus records carry no
run ID that syslog lines share, so a Caerus run and a terminal run that touch
the same package close together can still be confused, unless both sources
gain a common identifier.

**Fallback without socklog:** the pkgdb `install-date` (as in xtools
`xilog`) can still show *that* a package changed and when, including
terminal-run changes, but not from which version. Entries from it can be
listed but not reverted.

## Decision 2 — grouping syslog lines into transactions

- **G1. Time-gap clustering (recommended).** Start a new group when the gap
  to the previous package line exceeds N seconds (start with ~10 s; tune on
  real logs) or the tool changes (`xbps-install` ↔ `xbps-remove`). Pair each
  `updating to` with its later `Updated` line to get old → new.
- **G2. Day buckets** (what upstream does). Trivial, but useless for revert:
  "undo Tuesday" mixes unrelated runs.
- **G3. G1 + Caerus anchors.** Where a Caerus record exists, use its time
  window as the exact boundary; G1 elsewhere. Only meaningful with A.

## Decision 3 — what "revert" offers

- **R-a. Whole transaction (recommended first step).** One "Undo…" button per
  entry; the preview lists every inverse step, with unrevertible steps shown
  and excluded.
- **R-b. Per-package selection.** Same, with checkboxes in the preview. Useful
  when one upgrade in a big `-Su` broke something. Small step up from R-a
  since the preview already lists steps.
- **R-c. Revert to a point in time.** "Undo everything after X." Most
  powerful, highest risk: long chains, many cache misses, compound dependency
  changes. Likely a later addition built on R-a.

Inverse rules:

| Logged | Inverse | Needs |
|---|---|---|
| Installed `foo-1.0_1` | remove `foo` | still installed; warn if since upgraded or now a dependency of something |
| Updated `foo-1.0_1` → `foo-2.0_1` | install `foo-1.0_1` (downgrade) | `foo-1.0_1` in cache |
| Removed `foo-1.0_1` | install `foo-1.0_1` | cached; otherwise offer current repo version, labeled as such |

Steps are applied newest-first. Steps whose state has since changed (package
upgraded again, removed, or reinstalled) are flagged, not silently skipped.

## Decision 4 — how downgrades actually get installed

Because the cache has no repodata:

- **D1. Temporary local repository (recommended).** New helper verb (e.g.
  `REVERT <pkgver>...`): the helper hard-links/copies the needed `.xbps` +
  `.sig2` files from the cache into a root-owned temp dir, runs
  `xbps-rindex -a <dir>/*.xbps` on the staged package files (add mode takes
  the `.xbps` paths, not the directory), then `xbps-install -y -f -i -R <dir> -- <pkgver>...`,
  and removes the dir afterwards. Dry-run with `-n -i` first to feed the
  preview. `-i` excludes the configured repositories, so a missing dependency
  cannot be resolved from a remote repository instead of the staged cache.
  This is the same technique as xtools `xdowngrade`, which also checks that
  every package was registered and passes `-i`.
  The helper must validate pkgvers and resolve paths itself; it must not
  accept a directory from the client.
- **D2. Install the `.xbps` file paths directly.** Not supported by
  `xbps-install`; rejected.
- **D3. Only versions still in remote repos.** Void keeps only the latest, so
  this almost never works; rejected.

To verify during implementation:
- whether xbps checks signatures for packages from an unsigned local repo
  (expected: local repos are trusted, but confirm);
- **repolock** — a repo-locked package only takes updates from its own repo,
  so a temp-repo downgrade will be refused. Either unlock for the revert
  (and re-lock) or mark the step unrevertible with an explanation;
- dependency effects — an old version may need older shared libraries;
  include them when also cached and show the result in the preview;
- `noarch` file names in the cache (`*.noarch.xbps`).

### Keeping a reverted version

After a downgrade, the next system upgrade re-applies the update. Options:
offer "Hold reverted packages" in the revert preview (uses the existing
`HOLD` verb), unchecked by default; mention it in the result toast.

### Interaction with "Clean cache"

Either warn in the Clean cache confirmation that it removes old versions
needed for undo, or offer a mode that keeps versions referenced by the last
N transactions. Warning is the minimum.

## Platform scope

- **Void (xbps):** everything above.
- **Chimera / Alpine (APK):** keep the History dialog unchanged in v1.
  apk-tools v3 writes `/var/log/apk.log`, so import is a plausible follow-up;
  revert would need apk's cache and is a separate investigation.
- **Flatpak / AppImage:** out of scope.

## Suggested shape (if A + G1 + R-a + D1 are chosen)

- `caerus/src/backend/xbps_syslog.rs` — find and read socklog files (current +
  rotated, sorted by tai64n name), parse lines, group into transactions.
  Pure, unit-tested against fixtures copied from real logs (both line formats,
  alphanumeric versions, interleaved runs). Run off the main thread.
- `history.rs` — `v3` structured records; merge/match with syslog groups.
- `backend/revert.rs` — compute inverse steps, check installed state and
  cache availability, mark unrevertible steps with reasons.
- `caerus-helper` — `REVERT` verb implementing D1, with the same validation
  style as existing verbs.
- `history_dialog.rs` — "via Caerus" tag, Undo button, socklog hint.
- Revert preview reuses the pending-changes review / apply dialog.

## Open questions for review

1. Decision 1: A, B or C — and whether to add structured `v3` records.
2. Decision 3: start with R-a, or go straight to R-b?
3. Repolocked packages: temporarily unlock, or refuse?
4. Offer "hold after revert"? Default on or off?
5. Clean cache: warning only, or a "keep recent versions" mode?
6. Is a history horizon of the socklog rotation window (~months) enough, or
   should Caerus copy imported syslog transactions into its own store so they
   outlive rotation?
