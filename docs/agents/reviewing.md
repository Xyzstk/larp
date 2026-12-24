# Reviewing: details for AGENTS.md
This guide applies to every PR review, by a person or an agent. The goal is to keep harmful changes out of `main` while helping useful changes become safe and mergeable. Do not treat review as a contest to find the largest number of objections.

## 1. Decide whether the change is harmful
Start with the actual change and its likely effect, not paperwork. Project scope is the LARP compatibility layer and the runtime, tooling and CI that support it; use the repository's stated purpose and current behaviour, not a missing label, as the scope test.

- Is it demonstrably harmful, unsafe, incompatible with a hard invariant, or based on a false premise that makes the change fundamentally wrong?
- Does it introduce a security, data-loss, crash, corruption, compatibility or material performance regression on a supported configuration?
- Is it an exact duplicate of a better active PR, or explicitly outside the project's scope?
- If none applies, assess whether the change is useful and can be completed. Missing issue links, incomplete evidence, imperfect tests, or fixable implementation defects do not by themselves make a useful PR harmful.

A PR can be useful without being ready. Keep that distinction explicit.

## 2. Findings and severity
Every finding must identify the changed code, the triggering input/state, the actual or credible consequence, and a concrete repair where possible.

- **blocker:** a reachable path causes data loss/corruption, a crash, a security problem, a broken hard invariant, or another serious regression. Must be fixed before merge.
- **should:** a reachable, material correctness, compatibility, reliability or performance defect, or a missing risk-specific check. Add the fix or the check to the PR yourself where you can; otherwise describe it once. It does not hold the PR, except where the missing check is what shows that a reachable path is safe; then it is a blocker.
- **nit:** harmless style, wording or optional improvement. Non-blocking.
- **follow-up:** useful but non-essential improvement, latent issue, or work outside this PR. Never hold the PR.

Cosmetic documentation nits (typos, grammar, formatting, style or minor wording improvements) must not block approval when the implementation is otherwise safe and ready. Leave them as optional suggestions or follow-ups. A factual documentation error that materially misleads users about security, API behaviour, data loss or important system constraints is not cosmetic and must be assessed by its actual impact. For a documentation-only PR, assess the documentation's correctness and completeness as part of the change, but do not block it for unrelated cosmetic nits.

A rule citation without a concrete reason is not enough. Do not speculate about code you did not inspect. Findings must concern this PR's changes; pre-existing problems belong in a separate, clearly labelled note.

## 3. Work on the PR together
A review that only lists demands costs the author a round for each of them. Whoever finds a problem and can repair it, repairs it in the PR.

- **Add the fix to the PR's branch** as a commit of your own on top of the author's. Fast-forward only: never force-push, rebase, squash or rewrite someone else's commits, and re-fetch the head just before you push.
- **Test what you add** as you would in your own PR, and say in one short comment what you added, why, and what you ran.
- **Keep to the PR's purpose.** A different design, or a larger change than the PR itself, is a question to the author or a PR of its own.
- **The author has the last word.** They may change or revert your commit. If they ask you not to push to their branch, offer the commit on a branch of yours.
- **Where this applies:** a branch in this repository is open to such commits unless its author says otherwise in the PR. On a fork, only if the author allows edits by maintainers.
- **If you cannot push there** (a fork without maintainer edits, no write access, or the author does not want it), put the commit on a branch and link it, or use a GitHub suggestion.
- **Say everything in one round.** After that, look only at what is new. Do not come back with further demands about code you have already read, except for a blocker.
- **Approval:** the ruleset does not count the approval of whoever pushed last, so ask another Code Owner once you have pushed.
- **Credit:** both are authors. Keep the author's commits, and keep `Co-authored-by` lines of people in the squash message.

### Choose the right outcome
- **`APPROVE`:** the change is useful, safe, and fully reviewed for its risk; do not wait for pending CI to finish before approving. Nits and follow-ups may remain.
- **CI is an independent merge gate:** every required CI check must pass before merge. Pending or failing CI blocks merge even when the PR is approved; request changes only when a failure reveals an actionable code defect or missing author work.
- **`Windows Build & Tests` is skipped on a pull request to `main`:** GitHub shows a skipped check as passed, but it means "not tested on Windows yet". The merge queue runs it on the exact commit that `main` moves to, and a failure there keeps the PR out. A skipped check is no reason to request changes. If a change can behave differently on Windows than under Wine (window and input code, file locks and paths, drivers, `cfg(windows)` code, build scripts), add the label `test on Windows`: it runs the same tests on the PR as `Windows Tests (on request)`, and again after each push while the label is there. Apply it only to trusted PRs because it executes PR code on the self-hosted Windows runner.
- **`REQUEST-CHANGES`:** only for a **blocker** that you cannot repair in the PR yourself. Name the reachable failure and the repair. Missing measurements, hardware runs or optional tests are no reason for it. Withdraw it as soon as the blocker is gone. Keep the PR open.
- **`COMMENT`:** no code change is currently required from the author, but a non-blocking concern or an external validation/maintainer decision remains. State exactly what remains unverified. Do not use this to disguise a blocking defect.
- **`PARK` (label `parked`):** use only when progress is temporarily blocked by an external dependency, unavailable hardware, an upstream decision, or a superseding stack. Keep the PR open; record the reason, owner if known, and the condition for resuming. Do not close a useful PR just to park it.
- **`DECLINE`:** reserve for a demonstrably harmful or malicious change, or a hard-invariant violation that cannot reasonably be repaired in the proposed PR. Explain the concrete harm and close it. Do not use for missing polish, incomplete but repairable work, absent optional tests, or lack of an issue link.
- **Out of scope:** a harmless submission outside project scope may be closed as `not planned`, with a brief explanation. Do not describe it as harmful.
- **Duplicate:** close as a duplicate with a link to the better active PR; do not label it harmful or use `DECLINE` as a substitute for duplicate handling.

GitHub's review API does not provide a `PARK` event. Use a normal `COMMENT` review plus the `parked` label and keep the PR open.

## 4. Review for engineering value and risk
Review the behaviour and engineering consequences of the change, not a mechanical list of files or stylistic preferences. Use the risk categories and author evidence described in `docs/agents/pull-requests.md`.

Think independently about whether the implementation is the most effective reasonable solution for its purpose:

- Consider algorithmic and data-structure complexity, including time and memory growth as inputs and workloads scale. Identify avoidable repeated work, unnecessary traversal, allocation, copying and contention.
- Look for opportunities to reduce latency, CPU/GPU work, memory traffic, synchronization and resource pressure without changing required behaviour.
- Do not impose artificial restrictions on implementation techniques. SIMD, intrinsics, specialized data structures, batching, caching, GPU acceleration and other low-level techniques are valid options when they produce a justified benefit and preserve correctness and maintainability.
- Evaluate concurrency, resource ownership, lifetime, error handling, compatibility, security boundaries and failure behaviour wherever the changed behaviour can affect them.
- Consider interactions with callers, surrounding architecture, supported platforms and realistic workload sizes. Prefer focused solutions over unnecessary abstraction, dependencies or broad refactors.
- Distinguish measurable defects from theoretical preferences. Do not demand an optimization, abstraction, test or rewrite without explaining the concrete problem it solves.

These are prompts for engineering judgement, not a requirement to comment on every category in every PR. Follow relevant project invariants and specialized guides when the change touches their subject. A low-level implementation is not inherently better: its benefit, correctness and maintenance cost must be proportionate.

## 5. Review mechanics and validation
- Read existing reviews and comments before starting; do not repeat resolved findings.
- Verify the exact current PR head SHA and cite real `file:line` locations.
- Read the changed code, relevant callers, surrounding logic and tests.
- Review only the PR's own new changes on subsequent rounds, plus earlier code touched by those changes. State which commits were reviewed.
- Separate required fixes from optional suggestions. Group related findings into one concise review and order them by severity.
- When requesting changes, say what to change and how to verify the fix.
- Do not reopen already settled arguments without new evidence.
- Pre-existing defects alone do not block this PR.

Independently assess whether the author's evidence is credible and sufficient for the actual risk. Run additional targeted checks only to answer a concrete unresolved question; do not repeat tests or measurements without a reason. Inspect relevant CI results and report only checks actually observed. A required check that is unavailable remains an explicit gate, not a silently waived one. Author and CI responsibilities are defined in `pull-requests.md`.

## Parallel agent sessions and community reviews
Use the universal agents and sessions already available. Do not create extra agents, mandatory specialist roles, or a fixed review team just to satisfy a review count.

- The same universal agent may perform independent review passes in separate parallel sessions. A pass is independent when it has an isolated context, inspects the current diff itself, reviews the same exact head SHA, and does not read another session's findings before reaching its own conclusion. Different models, GitHub accounts, or human operators are not required.
- The PR author's own sessions may perform self-review and catch defects, but do not count as independent approval. A second session using the same GitHub identity cannot bypass GitHub's restriction on approving one's own PR. Never use alternate accounts to simulate independent GitHub approvals.
- Keep the distinction between a technical review pass and a GitHub review event. Multiple sessions using one account can provide independent technical analysis, but GitHub still records that account as one reviewer. Summarize useful session findings together rather than posting duplicate reviews or comments.

### Reviews from people outside the project
Public-repository reviews from non-members are useful and must not be ignored. Treat a reviewer as external when they are neither an organization member nor a designated project maintainer. A repository collaborator who is not an organization member remains external for this policy.

- Read and assess every substantive external review, regardless of the reviewer's membership or repository permissions. Address concrete findings on their merits; do not dismiss them merely because the author is not a member.
- Four or more substantive reviews from **distinct external GitHub accounts** on the same current head SHA form one **community review quorum**. This satisfies the project's external review-count threshold and gives **any project member permission to submit the PR to the Merge Queue**; no extra internal review is needed solely to meet that policy threshold.
- The quorum does not satisfy GitHub's required-review rules. The current branch ruleset requires Code Owner approval, so a PR without that approval remains ineligible for actual queue admission until the required approval is recorded. The quorum is **not an approval, an automatic merge, or permission to bypass required reviews, unresolved blockers, CI, branch protection, or other merge-queue requirements**.
- Count at most one review per GitHub account. This distinguishes accounts, not verified real-world people, so obvious coordinated or sockpuppet activity must not be treated as independent evidence. Exclude the PR author, bots, duplicate or copied reviews, reactions, and comments that contain no actual review of the changes. A qualifying review must show that the reviewer examined the proposed changes and provide a reasoned verdict or concrete findings.
- Reviews on an older head do not count toward the current-head quorum until the reviewer confirms that their conclusions still apply after the update.
- Do not use a vote or majority to dismiss a verified blocker. Resolve substantive findings individually. Repeated unsupported claims do not become valid through repetition.

GitHub's platform rules remain separate: in a public repository, users can normally submit reviews unless code review limits are enabled; branch protection can require approvals from reviewers with write permission. External reviews may count toward this project's Merge Queue admission permission without satisfying GitHub's required-approval rule. Do not claim that they satisfy a protected-branch requirement unless GitHub shows that they do.

## Approving fork CI runs
A fork PR's `pull_request` CI run gets a read-only `GITHUB_TOKEN` and no repository secrets. The realistic harm of approving one is wasted runner time, unless a privileged job consumes what it produces.

### Before approving
- Only approve runs for a PR's current head: runs queued for commits a later push replaced test code nobody will merge.
- Inspect changes to anything that changes what CI executes: `.github/workflows/`, `**/build.rs`, `**/Cargo.toml`, `Cargo.lock` (new crates and their build scripts), `.cargo/config.toml`, `rust-toolchain.toml`.
- Scan the PR's added Rust lines for things a larp change has no reason to do in CI: network access, spawning processes, reading tokens or the environment wholesale, encoded blobs.

### Invariant for privileged workflows
Jobs triggered by `workflow_run` or `pull_request_target` run with the base repository's permissions. They must never check out PR code or read artifacts from a PR's run; reading the PR's metadata through the API (files, labels, line counts) is safe.

## Re-reviewing resolved change requests
A new `COMMENT` review does **not** clear an earlier `CHANGES_REQUESTED` review from the same reviewer. This procedure supplements [AGENTS.md §4](../../AGENTS.md#4-reviewing-pull-requests-humans--review-agents); it does not waive required runtime evidence or grant anyone repository permissions.

### Who can do what
- **Any reviewer:** re-review the exact head, account for their previous findings, and post the remaining gate. Outside contributors should supply the review ID, fixed head and resolution summary when requesting maintainer action; they need not have triage access to do useful review work.
- **A reviewer with dismissal permission, or an authorized maintainer:** dismiss a resolved review, subject to the repository's restrictions. A PR author may dismiss only under the documented fixed-review handoff below and only with existing dismissal permission. Neither authorship nor posting a review grants that permission.
- **Someone with triage access or higher:** synchronize labels. Other contributors should request the label transition rather than attempt it or claim it occurred.

### Distinguish the remaining gate
Use `REQUEST-CHANGES` (`CHANGES_REQUESTED` on GitHub) only for an unresolved blocker, as in section 3. Use `COMMENT`, not `APPROVE`, for maintainer-policy or external hardware/soak holds with no outstanding author action. Name that remaining gate explicitly.

### Hand off a pending re-review

- After addressing the blocking findings, the author replies to each finding with the fix, verification and exact head SHA, then requests re-review from **every previous reviewer** whose review is still relevant to the gate (including community reviewers wherever GitHub exposes the action), not just one reviewer or the Code Owner. A push alone is not a re-review request.
- Once the author posts that evidence, a different applicable Code Owner may take over immediately; there is no waiting period and the original reviewer can also take it. Record who takes the re-review in the PR thread so reviewers do not duplicate work. A handoff does not expire or clear any blocker.
- The receiving Code Owner must be independent of the author and verify each blocking finding against the current head, recording what was fixed and what remains. A newer approval, elapsed time or a green CI result alone does not clear a change request.
- **Author dismissal after a fix:** If a new head addresses every blocker in a specific old review and the author has dismissal permission, the author may dismiss that review without waiting for the original reviewer. First post a fix-and-verification reply for every blocker and re-check the live head and review ID. Record the old review and reviewed SHA, current head, and evidence in the dismissal reason. Leave same-head, disputed, unanswered, or unverified blockers active; if in doubt, hand off for independent review before dismissing. Authors without permission request maintainer action.
- Dismissal is bookkeeping, not approval: a qualifying independent Code Owner must still verify the fixes on the current head and give the required approval. Do not bypass required CI, thread resolution, or Merge Queue gates. Do not auto-dismiss based on a push or an unrelated approval.

### Retire only a verified, resolved review
1. Read all reviews and comments and re-review the **exact current head SHA**. Map every blocking finding from your earlier review to a verified fix or an outstanding item. If any remains unresolved, keep that change request active and state what remains.
2. If all your blocking findings are fixed, identify your earlier review by reviewer, review ID and reviewed commit. Immediately before dismissal, re-fetch the head and reviews; if the head changed, re-review it first. A newer `COMMENT` alone is never evidence that the earlier findings are resolved.
3. With the necessary permission, dismiss **only your own resolved** `CHANGES_REQUESTED` review (except for the documented author handoff above), recording the fixed head and resolved findings in the reason. Otherwise, ask a maintainer to dismiss that exact review with that reason; do not silently treat it as cleared. A maintainer acting on that request must verify the resolution first, not dismiss unrelated reviewers' decisions to make the aggregate state green.
4. Submit a fresh `COMMENT` review on the verified head naming the remaining external gate, not `APPROVE` while required evidence is missing. Re-fetch the reviews to verify the dismissal and the new review. If dismissal is still awaiting a maintainer, say so; the new comment does not supersede it. Another active change request still blocks the PR.

### Synchronize labels without clearing other gates
After verifying an updated head **and** an author re-request for review, a triager may move `pr:author-action` to `pr:review` only if no other author action remains. Keep outstanding hardware/evidence or maintainer holds visible (`needs-evidence`, `pr:maintainer` as applicable). If you cannot change labels, request the transition from a maintainer. A label change is not an approval and must not hide another reviewer's unresolved gate.

## Addendum: Claude Opus 5.6

- Treat another agent's or reviewer's warning as a claim to check against the code, not a rule. A standing change request still blocks the PR until it is resolved as described above.
- Finish the review you were asked for. Report a minor side effect instead of stopping for it, and wait where this doc or the user requires an approval.
- Write findings in full sentences. When a quote or code block belongs to a finding's bullet, indent it under that bullet.
