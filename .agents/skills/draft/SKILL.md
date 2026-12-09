---
name: draft
description: >-
  Draft or revise an issue the maintainer can read in about a minute. Use to
  file a new GitHub issue or follow-up, or to update an existing issue after
  a review or plan changes it. Keep the problem, cause, fix and open decisions
  visible, with implementation details in a collapsed Agent instructions section.
---

# Draft a GitHub issue

Choose the target repository before reading or writing an issue. Use the repository the maintainer named (including a qualified issue reference); otherwise use the checkout's GitHub `origin`. A named companion repository may differ from `origin`. If the named repository and issue reference disagree, or the target is unclear, stop and ask. Verify its host and owner/name with `gh repo view "$repo" --json url`, then pass that `HOST/OWNER/REPO` as `--repo "$repo"` to every issue operation.

Read the target repo's AGENTS.md first. It holds what this skill leaves to each repo: the glossary, the security policy, the conflict files, and the labels that keep an issue for a local plan.

## Two parts

An issue has two readers, and each gets a part of its own.

- **The visible part is for the maintainer.** It answers three questions without the code: does this matter, is the fix right, and what must I decide? It is at most 200 words, plus at most 50 for each open decision, so it reads in about a minute.
- **The agent instructions are for the implementer.** They sit below it, collapsed, and hold everything else: the scope, the Accepted when checklist, detail, alternatives, code pointers, tests, ordering and provenance. They are as long as the work needs.

A sentence that helps the maintainer decide is visible. A sentence that helps someone do the work is collapsed. When in doubt, collapse it.

## The visible part

Use these `##` headings, in this order, and no others:

1. **Problem.** What goes wrong or is missing, who it affects, and how badly, in at most three sentences and 60 words. Start from what a user sees.
2. **Cause.** Why it happens, as one plain story, in at most three sentences and 60 words. Leave it out when there is no mechanism to explain, as for most features and cleanups.
3. **Fix.** The change and what users will notice, in at most three sentences and 70 words. A change that breaks anything says so in a sentence that starts "Breaking:". Where a reader would ask "why not X?", answer it in one sentence.
4. **Decisions needed**, only while one is open. One bullet per decision: the question in bold, then "Recommendation:" and one reason, in at most 50 words. A longer case for it goes under Detail.

The caps are ceilings, not targets. The visible part is prose, apart from the decisions. It has no tables, code blocks, case lists, links to code, test names or review IDs. Keep code identifiers out of it. Where a decision needs one, such as the name of a setting, give it in backticks after the plain description.

An agent never settles a design question. It asks, recommends and says why. Once the maintainer answers, fold the answer into Fix and delete the bullet. The section goes with its last bullet.

### A parent

A parent issue's visible part has its own headings:

1. **Goal.** What the work delivers, what is done, and what comes next, in at most three sentences.
2. **Sub-issues.** One line each, in reading order: the link, what it does in at most 15 words, and "done" or "blocked on …" where that applies.
3. **Decisions needed**, as above.

The sub-issue lines fall outside the 200-word budget. Findings with no issue of their own, the rules the work keeps, set-aside ideas and prior art go under Detail in its agent instructions. A parent needs no Scope or Accepted when, since its sub-issues carry the work.

## The agent instructions

The visible part ends where they begin:

```markdown
<details>
<summary>Agent instructions</summary>

**Scope**

- Touches: …

</details>
```

Keep a blank line after `<summary>` and before `</details>`, or GitHub shows the Markdown raw. Inside, each section opens with its bold label on a line of its own, in this order. Scope and Accepted when are required. Leave out any other section with nothing to say.

1. **Scope.** What lets issues run side by side without conflicting:
   - Touches: the packages and files the fix changes.
   - Conflict files: which of the repo's conflict files it touches, as AGENTS.md lists them, or "none".
   - Lands in: the repos, and the issues it depends on or blocks.
   - Checked at: the `main` commit its claims were checked against.
2. **Accepted when.** The checklist the fix is built and reviewed against. See below.
3. **Detail.** What the visible part leaves out: background concepts, the cause case by case, what changes for each kind of user, the full case for a recommendation, and gaps left out of scope.
4. **Alternatives considered.** One line each, with why not.
5. **Where the code is.** Code pointers, as permalinks at the Checked at commit.
6. **Tests.** What to add or change, and the tests to copy.
7. **Ordering.** Every issue this one waits for, blocks, or can't be worked on beside.
8. **Source.** Where the finding came from, review IDs such as `R-2` included.

Write these for an agent that has none of your context: full paths, permalinks and exact commands. Tables, code and long lists are fine here. Each fact still has one home.

### Accepted when

Every item can be checked without judgement:

- a named test, in a named suite, that fails without the fix;
- for a change no test can see, such as a removal, searches and counts anyone can run: an `rg` that finds nothing, or a count that falls from one number to another;
- the exact verification commands for what the fix touches;
- every docs line that must change, and the release-notes line for any change a user can see, a fix included.

"Works correctly" or "is documented" is not an item. [references/examples.md](references/examples.md) has models.

## Writing rules

These hold everywhere, and in the visible part most of all:

- Short, plain sentences, one idea each.
- Use the glossary's terms, and link each on first use. Never invent one. Where an everyday word means something else in the glossary, use it only in the glossary's sense, or choose another word.
- Explain any other term the maintainer may not know in a short clause, or leave it to the agent instructions.
- A code name is a pointer, not the subject. Write "the retry loop (`fetch_with_retry`)", not "`fetch_with_retry` loops over `attempts`".
- Every issue you mention gets a short gloss, such as "#123 (one retry policy for every client)". An issue in another repository is `owner/repo#123`, since a bare number means this one.
- Name what each version number belongs to, as in "Rust 1.85", never a bare "1.85".
- Call common things by their plain names. A test is a test, never a house nickname such as "row".
- The comment rules in AGENTS.md are for code, not for issue text.
- A vulnerability follows the repo's security policy. Where AGENTS.md states none, ask the maintainer before filing it. No issue adds detail about a finding held in a private advisory.

The drafts this skill replaced were hard to read because they:

- opened with a function, a file or an internal record, before saying what goes wrong;
- used private vocabulary the glossary doesn't define;
- gave the cause as several precise cases rather than one story;
- buried the effect a user sees paragraphs in;
- wrote the fix as implementation steps;
- spent a page on background and alternatives before the maintainer reached the question.

## Titles

At most 70 characters. A bug's title names the symptom. A feature's title starts with a verb. Neither leads with a code name or an internal term.

| Before | After |
|---|---|
| Link signatures: only each function's first boot importer is checked | Link signature mismatches go unchecked for guests that load after boot |
| A dropped HTTP request stops its guest | A guest keeps running after its HTTP client disconnects |
| Invocation lease: one deadline per HTTP invocation | Enforce the deadline an HTTP guest is told |

The first hides the symptom behind internal terms. The second states the fix as if it were already true, so it reads as the bug. The third names a feature after its mechanism.

## Cross-repo work

A change across repos is one issue per repo, each linking the others. A downstream issue is blocked until the upstream release it needs is published.

## Before you post

1. Check every claim against the target repository's current `main`, and record the commit under Scope. Check a claim about what a library does in the source of the version the lockfile pins.
2. Count the visible words, headings included but sub-issue entries excluded: `awk '{sub(/[[:space:]]+$/, "")} /^<details>/{exit} /^## /{subs=($0=="## Sub-issues"); n+=NF; next} !subs{n+=NF} END{print n+0}' issue.md`. Over the budget, cut, or move the detail into the agent instructions.
3. Run the cold-reader check, and revise until it passes.
4. Create with `gh issue create --repo "$repo" --title "$title" --body-file "$file"`. For an edit, use `gh issue edit "$number" --repo "$repo" --body-file "$file"` and add `--title "$title"` only if the reviewed title changed. Read back the saved title and body from the same repository.

Post only when the maintainer asked you to file or update the issue, directly or through a skill such as `/implement`. Otherwise show the draft and stop.

The cold-reader check uses a fresh, read-only subagent. Asking to file or update an issue with this skill is the maintainer's request for that subagent. Where subagents are unavailable, say the check couldn't run and ask the maintainer whether to post without it. Give it the title and the visible part, everything above `<details>`, and the glossary if AGENTS.md names one, with this prompt:

> Read only the issue below and the glossary. Do not open other files or search code. In three sentences, say what the problem is, why it happens and what the fix is. Then list every word, name or issue reference you could not understand.

For a parent, the second sentence asks instead what the goal is, what its sub-issues do, and what is still undecided.

The draft passes when the summary matches what you meant and nothing left on the list is a gap in the draft. A gap is a term used without explanation, a contradiction, or a case left out. A link the reader could not open, or a request for detail the agent instructions hold, needs no change. Revise the draft, never the prompt, and use a new subagent for each re-check.

## Editing an issue

- Rewrite in place, so the body reads as one current statement. Never append an "Update" section.
- An issue in the earlier shape, with a Summary heading and collapsed Implementation notes, is rewritten into this one whenever it is edited.
- When a fact changed, say what changed and why in a comment of at most three sentences.
- Leave the board status and sub-issue links alone.

## More

- [references/examples.md](references/examples.md): a bug before and after, Accepted when for a fix and for a removal, and a parent.
