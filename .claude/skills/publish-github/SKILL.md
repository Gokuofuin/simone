---
name: publish-github
description: Put a clean snapshot of one commit on the public GitHub copy of simone (one new commit, no history, no personal data). Use only when the owner asks for a push to GitHub.
---

# Publish a snapshot to the public GitHub copy

The public copy is `Gokuofuin/simone` on GitHub. It gets **one snapshot commit for each publish**. It never gets the history of `origin`. The history holds personal data in the commit authors and old project names, so a push of a branch is not allowed.

Last run: 2026-12-23 (snapshot of `public-clean`).

## Setup (one time, on the owner's PC)

- Deploy key with write access: `~/.ssh/simone_github_ed25519` (public half in the GitHub repository settings, Deploy keys).
- `~/.ssh/config` has the alias `github-simone` (HostName github.com, User git, IdentityFile the key above, IdentitiesOnly yes).
- Test: `ssh -T git@github-simone` must answer `Hi Gokuofuin/simone!`.
- Remote: `git remote add github git@github-simone:Gokuofuin/simone.git` (once, if `git remote -v` does not show it).

## Checks before the publish (all must pass)

Set `R` to the commit to publish (for example `R=public-clean`).

1. **The blocklist file is there.** The owner keeps a list of words that must never be public (personal data, names, local file names) in `~/.config/simone/publish-blocklist.txt`, one extended regex on each line. The file is not in the repository. If it is missing, stop and ask the owner.
2. **No blocked file names.** This must give no output:
   ```
   git ls-tree -r --name-only $R | grep -i -E -f ~/.config/simone/publish-blocklist.txt
   ```
3. **No blocked words in the files.** This must give no output:
   ```
   git grep -n -I -i -E -f ~/.config/simone/publish-blocklist.txt $R
   ```
4. **No secrets.** This must give no output:
   ```
   git grep -n -I -E "ghp_[A-Za-z0-9]{30,}|github_pat_|AKIA[0-9A-Z]{16}|-----BEGIN [A-Z ]*PRIVATE KEY|xox[bp]-" $R -- ':!.claude/skills/publish-github/SKILL.md'
   ```
   (The skill itself holds the patterns, so it is left out.)
5. **No game data** (rule 1 of `AGENTS.md`). Read the largest files, and make sure that they are source or hand-written shaders:
   ```
   git ls-tree -r -l $R | sort -k4 -n -r | head -15
   ```

If a check finds something, fix it in a commit on `origin` first, then publish that commit.

## Publish

```
git fetch github main
TREE=$(git rev-parse "$R^{tree}")
NEW=$(GIT_AUTHOR_NAME=Gokuofuin GIT_AUTHOR_EMAIL=Gokuofuin@users.noreply.github.com \
      GIT_COMMITTER_NAME=Gokuofuin GIT_COMMITTER_EMAIL=Gokuofuin@users.noreply.github.com \
      git commit-tree "$TREE" -p github/main -m "simone snapshot <date>")
git push github "$NEW:refs/heads/main"
```

- The parent is the current `github/main`, so the push is a fast-forward. Never force push.
- The author is the GitHub account name with its noreply address. Never use the owner's real name or email.
- The message names no commit hash of `origin` and no person.

## After the publish

- Check that `git ls-remote github main` shows `$NEW`.
- Check the repository page on GitHub: the file list and `README.md`.
- Tell the owner the commit that was published and the checks that passed.
