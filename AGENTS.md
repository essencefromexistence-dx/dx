# AGENTS.md — Dx Code repository rules

## Hard rules

1. **NEVER push without an explicit, current instruction from the user.** "Push",
   "commit and push", "redeploy" etc. must be stated by the user in the message
   that authorizes it. Completing a commit, a build, a deploy preparation, or a
   dry-run is **not** authorization to push. When in doubt, do not push — report
   the local state and wait.
2. **A commit is local until the user says push.** After committing, verify with
   `git status -sb` and report the ahead count; do not call `git push` on your own.
3. **Never delete source to resolve a git problem.** Ignored/untracked source
   (`crates/`, `web/`, `docs/`, `zzz/`) is user work; a conflict or a large diff is
   a reason to report, not to delete or force-add blindly.
4. **Fix defects in the repo that owns the file.** This repo is
   `essencefromexistence-dx/dx`; the hub `G:\Dx\AGENTS.md` governs the hub only.
5. **Do not claim upstream parity that was not verified.** A `merge-tree` exit
   code is a dry-run: report the conflict *types* (content vs modify/delete caused
   by ignore rules), not a raw inflated file count.

## Working agreement

- Local edits, commits, builds and dry-run checks are allowed without asking.
- Deploying to Vercel, R2 or npm, changing remote visibility/branch defaults, and
  **any push** require the user's explicit go-ahead in the current turn.
- Keep the source tree (`crates/`, `web/`, `docs/`) tracked; only `zzz/` stays
  ignored as local scratch.

MIT OR Apache-2.0
updated: 2026-11-28 00:00 UTC
