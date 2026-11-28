## Agent skills

### Issue tracker

Issues and specs are local markdown files under `.scratch/<feature>/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five-role vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` + `docs/adr/` at the repo root. See `docs/agents/domain.md`.

### Auto language

Before changing how "auto" detects, chooses or keeps the spoken language, or how the recognizer calls Whisper to decode or detect, read `docs/adr/0001-auto-language-detection.md`: its rules each prevent a measured failure (wrong language, translation, a language stuck for the Dictation).

## Worktrees

Subagent `isolation: "worktree"` is refused here (the editor's `c:\` path vs git's `C:/`). Create worktrees by hand with `git worktree add -b <branch> WORKSPACE_DIR/../AloudType-wt/<name> <base>` and have the subagent `cd` there and edit nothing outside it.
