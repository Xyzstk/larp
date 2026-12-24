# Preparing a pull request
Read this guide when opening or substantially updating a PR. Read `coding.md` and `testing.md` only for the code and tests you are changing.

## Purpose before paperwork
A PR should explain the problem, the benefit, the scope and the risk. A linked issue is useful, but not mandatory when the change is clear and independently justified. Do not invent an issue or reproduction merely to satisfy a form.

Before opening a PR, search for genuinely overlapping work in the backlog and open PRs. Build on an existing implementation where practical. Close exact duplicates with a pointer to the better PR; do not treat a merely related change as a duplicate. Existing `goal:*` labels may be used to group and browse PRs, but they are optional planning metadata, not an admission gate or a reason to reject useful work.

Keep one coherent purpose per PR. Necessary tests, documentation and small supporting changes belong with that purpose. Unrelated cleanup and speculative refactors belong elsewhere.

## Risk classification
Choose the lowest category that accurately describes what the changed code can affect. File location alone does not determine risk.

- **LOW:** documentation, localization, isolated UI/text, or a local change with no meaningful effect on shared state, resource lifetime, compatibility or performance.
- **MEDIUM:** ordinary application logic, shared helpers, configuration, input/audio behaviour, or changes that affect multiple callers.
- **HIGH:** unsafe/FFI, GPU resource lifetime, D3D12/Vulkan synchronization, shader translation/cache semantics, concurrency/atomics, security boundaries, or a claimed optimization on a hot path.

When uncertain between two categories, use the higher one and explain why.

## Author verification and evidence
The author is responsible for focused checks that establish the changed behaviour and support the PR's claims. Choose the smallest meaningful verification for the actual change; do not run broad suites merely because they exist.

- **LOW:** inspect the diff and run relevant lightweight checks. Add a test only when it meaningfully verifies behaviour.
- **MEDIUM:** exercise affected behaviour and important caller/error paths; add a regression test when there is a meaningful test seam.
- **HIGH:** identify the relevant invariants and failure modes, then provide focused tests or the strongest practical evidence for them. Hardware or driver validation belongs here only when the changed contract cannot be established by source inspection or automated checks.

For a bug fix, add a regression test when the defect can be meaningfully reproduced in a test. If no useful test can exercise it, explain the limitation and provide the strongest practical alternative. Do not add a ceremonial test that cannot fail for the original defect.

For performance claims, follow `performance.md` for scope-appropriate metrics and comparison. A function-level change may use a focused before/after measurement with the same input and environment; it does not imply a requirement to build or test the entire application locally. Do not benchmark unrelated paths merely because the changed code is near them.

For Rust changes, run the narrowest useful `cargo test` first: target the changed test with a filter, then run the affected crate's relevant tests when needed to cover interactions. Include dependent or caller crates only when the changed interface or behaviour reaches them. A workspace-wide `cargo test --workspace` on every iteration recompiles and reruns large amounts of unrelated code, slowing feedback without adding useful signal for a one-function change. Do not make it a routine local gate; CI owns broad workspace, integration and platform-matrix validation.

Do not run a full workspace build or test suite locally when focused checks adequately establish the change; repository-wide builds, integration coverage and platform/configuration matrices belong to CI. Report exactly what ran and what did not. Never claim hardware validation, benchmarks or CI results that were not observed.

## On by default
Players do not know our variables. An improvement behind a switch that is off reaches nobody, and nobody finds its faults.

- **Ship it switched on** when its tests pass and no known fault is open on a supported configuration. A speed measurement or a hardware run that nobody has made yet is stated in the PR; it is not a reason to leave the change off. That is different from missing evidence of correctness: if a card, driver or format takes a path of its own that no test covers and that can crash or corrupt, the change stays off there until it is covered (see the end of the next section).
- **Give a risky change an off switch**, so that a player can go back with one line and a report can say whether it helped. A change that is correct and no slower everywhere needs no switch.
- **Limit it to where it works.** If it is known to fail on a card, a driver or under Wine, it is off there, by the property that causes the failure, and on everywhere else.
- **Leave it off only for** diagnostics, matters of taste (how the picture looks, input delay against frame rate) and changes with a known open fault. Say in the PR which of these it is.
- **If a report shows a fault,** turn it off or revert it first and repair it after that.

The hard invariants in `AGENTS.md` stand, above all: never break Windows NVIDIA `main`.

## If evidence or access is missing
Missing evidence is not proof that the implementation is harmful.

- If a focused test or measurement is missing, whoever can provide it adds it to the PR, the reviewer included.
- If validation requires hardware, credentials, an upstream decision or another external dependency, record the missing gate and park the PR open.
- If the code is useful but has a fixable defect, repair it in the PR (`reviewing.md` section 3). Do not close it merely because it is not ready today.

A PR must still not merge while a required safety or correctness check remains unresolved. Keeping useful work open is not permission to bypass the gate.

## After pushing a review fix

A commit is **not** a re-review request. GitHub can keep an earlier `CHANGES_REQUESTED` decision active after the code is fixed, and a push alone does not reliably put the PR back in front of its reviewers. The PR can therefore remain blocked or be abandoned unless the author completes this handoff:

1. Re-fetch the PR head and all reviews. Verify every blocking finding against the exact new head; do not assume a fix from the commit message.
2. Trigger **Re-request review** for **every previous reviewer** whose review needs another pass, including community reviewers wherever GitHub exposes the action. Do not stop after requesting only one reviewer. If GitHub does not offer the action for an account, ask a maintainer to route the re-review and state who is still outstanding.
3. Retire each resolved `CHANGES_REQUESTED` review with **Dismiss review** and a specific reason, for example: `Resolved on <head SHA>: <finding(s) fixed>`. Dismiss only a review you are authorized to dismiss; otherwise ask its reviewer or a maintainer to dismiss that exact review with the same evidence. Never dismiss an unresolved finding or another reviewer's decision just to make the PR green.
4. Re-fetch reviews and requested reviewers to confirm the handoff. A new commit, a new `COMMENT`, or a label change does not by itself clear an older change request. Keep the PR marked as blocked until every active change request is resolved and required reviewers have been re-requested.

If dismissal or re-review is awaiting someone else, say exactly which review/reviewer and what action is needed in the PR thread. Do not silently treat the request as cleared.

## PR description
Keep the summary short and lead with the benefit. Include:

- What problem is solved and what changed.
- Why the change is useful and its intended scope.
- Risk category and affected subsystems/platforms.
- Relevant focused tests, CI, measurements or hardware checks actually performed.
- Important checks not performed and why.
- Related issue or overlapping PR, if any.

Mention new environment variables, configuration switches, hot-path work, cache impact and compatibility effects only when applicable. Do not fill irrelevant sections with `N/A`.

## Addendum: Claude Opus 5.6

- Write in full sentences and plain words. Keep a description short by leaving out points that don't matter, not by clipping grammar.
- When a quote or code block belongs to a bullet, indent it under that bullet so the list stays one list.
