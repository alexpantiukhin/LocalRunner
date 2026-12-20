---
name: request-improvement
description: >-
  Use to hand in requests for improving LocalRunner itself: a list of remarks after a task or
  any remark at any time (a defect, an unclear message, a gap between the documentation and the
  behavior, an extra manual step, a missing capability). Keeps what belongs to localrunner, checks
  open and closed issues for duplicates, groups the rest and files issues by the rules of the
  project. Triggers: "request an improvement", "suggest a change to localrunner", "report a
  problem with localrunner", "file a feature request", "предложи доработку", "заведи замечание по
  localrunner", "есть предложения по localrunner", "сообщи об ошибке в localrunner".
---

# request-improvement

Inputs: a list of remarks (or one) given by the user, or the problems met during the task that just ended. Nothing is filed without the user's yes.

1. Mode. `gh auth status`: no `gh` or no login means draft mode (step 6, last bullet). With a login run `gh api repos/alexpantiukhin/LocalRunner --jq .permissions.push`: `true` is the maintainer mode (the user sets labels and the issue type), `false` or an error is the contributor mode (any account may open an issue, only a maintainer sets labels and the issue type). Say which mode you work in.
2. Collect. Take the remarks the user names; after a task, also list the ones you met yourself and had to work around (an error, a message that did not say what to do, a documentation that disagrees with the behavior, a manual step that could be automatic, a missing capability). A bypass is named out loud, never silent. For each remark keep four facts: what happened, what was expected, how it got in the way, a possible fix. Ask only for what is missing. Get the version from `localrunner --version` and the OS from the session; add the exact command and the text of the error when there is one.
3. Scope. Decide for each remark where it belongs, and return the ones that are not localrunner's with a word on where they go:
   - It names a language, a toolchain or a test framework as something the daemon, the queue or the scheduler should know: the core is generic, this is a profile of the consumer project (`.localrunner/profiles.toml`).
   - It asks for other limits, quotas, priorities, tags, secrets or services of a particular runner or pool: these values belong to the owner of the runner and are set with `localrunner config` and `localrunner policy`; it is not a defect.
   - An order refused because it does not fit any runner (timeout above the ceiling, memory, cores, tags) is the intended behavior: split the job or ask the runner's owner.
   - The failure is in the consumer project (its tests, its build, its profile) and not in localrunner: `localrunner profile check` and `localrunner explain <job-id>` tell the two apart.
   - It cannot be repeated on the newest release: ask for the upgrade first.
   In scope stay: a defect, a message or a document that misleads, a capability the CLI lacks (the dashboard shows nothing the CLI cannot), a step of the plugin that disagrees with the binary.
4. Duplicates, open and closed. The titles of the project are in English and in Russian and a search matches words, so search each remark in both languages. Always also read the list of declined work, `gh issue list --repo alexpantiukhin/LocalRunner --state closed --label wont --json number,title`, and compare each remark with it by meaning. For each remaining remark run two or three searches with different words: `gh issue list --repo alexpantiukhin/LocalRunner --state all --search "<words>" --json number,title,state,labels,closedAt --limit 30`, then read the body and the comments of every candidate with `gh issue view <number> --repo alexpantiukhin/LocalRunner --comments`: the title alone is not enough. Decide by the content:
   - open, same subject: no new issue; add a comment only when the remark brings a fact the issue lacks;
   - closed as done: compare the release of the fix with the user's version; when the fix is newer, the answer is an upgrade, not an issue;
   - closed with `wont` or as not planned: show the reason (the issue may give none: say so); file nothing unless the user has a new argument, and then comment on that issue instead of opening a second one;
   - no match: a new issue.
5. Group by meaning. Remarks with one cause, one command or one goal of the user become one issue (a list of points); different goals stay apart even when they were met in one task. Show the user a table: remark, action (new issue, comment on #N, answered by an existing issue or a release, returned as not ours) and the reason.
6. Draft and file, after the user confirms the table.
   - Title and text are in English whatever language the user speaks; the answer to the user is in the user's language. Body: `## Summary`, `## Why` (what got in the way), `## Expected behavior`, `## Definition of done`; the version, the OS and the exact command with its output where they matter. No names of people, no paths of the user's projects, no tokens, join codes or secret values, nothing from the user's repository without the user reading it first.
   - Show each draft and wait for a yes. Keep the text in `temp/` and pass it as `--body-file`.
   - Maintainer mode: one priority label of the project, `must`, `should`, `could` or `wont`, proposed with a reason and confirmed by the user; no other scale. Also the issue type (a GitHub issue type, not a label): `Feature` for a request for a new capability (something the CLI, the plugin or the documentation does not do yet), `Bug` for something that does not work as designed; a message, a document or a step that misleads is a `Bug` too when it disagrees with the behavior. Propose the type with the label and let the user confirm it; a remark that is neither stays without a type. `gh issue create --repo alexpantiukhin/LocalRunner --title <title> --label <label> --milestone backlog --body-file <file>` prints the URL of the issue; then set the type with `gh api -X PATCH repos/alexpantiukhin/LocalRunner/issues/<number> -f type=<Feature|Bug>`. A comment is `gh issue comment <number> --repo alexpantiukhin/LocalRunner --body-file <file>`.
   - Milestone (maintainer mode): every new issue goes to the milestone `backlog`, always pass `--milestone backlog`. Moving an issue from `backlog` to a release milestone (`v1`, `v2`) is the maintainer's decision when the work is planned; never choose it yourself.
   - Contributor mode: the same command without `--label`, `--milestone` and the type; the maintainer sets the priority, the milestone and the type when the issue is read. Say in the text whether it is a defect (`Bug`) or a wish for a new capability (`Feature`).
   - Draft mode (no `gh`): print the text for pasting and the link `https://github.com/alexpantiukhin/LocalRunner/issues/new?title=<title>&body=<text>` with both values percent-encoded; when the text is too long for a link (over about 6000 characters) give only `https://github.com/alexpantiukhin/LocalRunner/issues/new` and the text.
7. End with the links of the issues and comments created and the list of what was not filed and why. Never close, relabel or reopen an issue of someone else, and never start the work on a filed issue unless asked.
