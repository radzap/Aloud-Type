## Agent skills

### Issue tracker

Issues and specs are local markdown files under `.scratch/<feature>/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five-role vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` + `docs/adr/` at the repo root. See `docs/agents/domain.md`.

## Worktrees

Subagent `isolation: "worktree"` is refused here (the editor's `c:\` path vs git's `C:/`). Create worktrees by hand with `git worktree add -b <branch> WORKSPACE_DIR/../AloudType-wt/<name> <base>` and have the subagent `cd` there and edit nothing outside it.
