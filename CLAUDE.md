# simone: Claude Code instructions

@AGENTS.md

## Claude Code only

- `AGENTS.md` (imported above) holds every project rule. Put a new rule there, not here, so that the other agents get it too.
- `.claude/settings.json` blocks force pushes and pushes to `upstream`, and turns off the co-author line. Keep `includeCoAuthoredBy` at `false`.
- Before a task with more than one step, make a todo list, and mark each item done when it is done.
- Read a file before you edit it. Prefer an edit to a full rewrite of an existing file.
- Use the skills in `.claude/skills/` when a task matches one. Add a skill when a procedure will be needed again.

## Coordinator and sub-sonnet

- The main window is the coordinator (Opus, high effort). It plans the work, splits it into narrow tasks, gives the tasks to agents, reviews the results and reports to the owner.
- Give every coding and debugging task (write, change, build, test or debug code) to the `sub-sonnet` agent (`.claude/agents/sub-sonnet.md`: Sonnet, high effort). Do not write the code in the main window.
- Read-only searches of the code can go to the `Explore` agent. Small lookups (a few files) the coordinator does itself.
- Give sub-sonnet one narrow task in each brief: the goal, the files, what is already known or ruled out, and how to verify. Independent tasks can run in parallel.
- Review the report of sub-sonnet before you accept it: read the diff and check that it ran the tests. Then tell the owner what was checked and what was not.
